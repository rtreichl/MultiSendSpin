//! Turns every sound card of this computer into a Sendspin player.

mod api;
mod app;
mod audio;
mod cards;
mod config;
mod default_pa;
mod devices;
mod discovery;
mod env;
mod error;
mod line_in;
mod logs;
mod mqtt;
mod player;
mod signalr;
mod sinks;
mod triggers;
mod update;

use std::sync::Arc;
use std::time::Duration;

use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use app::App;
use logs::{LogLayer, Logs};

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let [command, container, image, dir] = &arguments[..] {
        if command == "replace" {
            return update::replace(container, image, dir.as_ref()).await;
        }
    }
    let env = env::Env::detect();
    let logs = Arc::new(Logs::default());
    // The libraries are chatty, so LOG_LEVEL only applies to our own code. RUST_LOG sets everything.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(format!(
            // This one reports an error whenever a stream is closed on purpose.
            "warn,pulseaudio::client::reactor=off,multisendspin={}",
            env.log_level
        ))
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(LogLayer(logs.clone()))
        .init();
    tracing::info!(
        "MultiSendSpin {} ({}), config in {}",
        env.version,
        env.name(),
        env.config_dir.display()
    );

    match env.proxy {
        Ok(Some(env::ANY)) => {
            tracing::info!("The web UI lets in every device that has the password")
        }
        Ok(Some(proxy)) => tracing::info!("The web UI also lets in the proxy {proxy}"),
        Ok(None) => {}
        Err(reason) => tracing::warn!("TRUSTED_PROXY is ignored: {reason}"),
    }
    let web_url = std::env::var("WEB_URL").unwrap_or_default();
    if !env.haos && !web_url.is_empty() && env.public_web_url().is_none() {
        tracing::warn!("WEB_URL is ignored: it has to start with https://");
    }

    let port = env.port;
    let address = env.web_address();
    let app = Arc::new(App::new(env, logs));
    let listener = match tokio::net::TcpListener::bind((address, port)).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!("Port {port} is not available: {error}");
            std::process::exit(1);
        }
    };
    tracing::info!("Web UI on port {port}");
    let mut terminate = signal(SignalKind::terminate()).expect("signals are available");
    let work = async {
        tokio::join!(
            async {
                axum::serve(
                    listener,
                    api::router(app.clone())
                        .into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
                .expect("the web server runs")
            },
            async {
                app.start().await;
                tokio::join!(devices::watch(app.clone()), async {
                    // On HAOS, PulseAudio runs outside of the container and finds cards itself.
                    if !app.env.haos && !app.env.mock {
                        audio::hotplug::run().await;
                    }
                });
            },
            app.players.broadcast(&app),
            app.discovery.run(),
            app.triggers.run(&app.status),
            app.mqtt.run(&app),
        )
    };
    tokio::select! {
        _ = work => {}
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
        () = app.restart.notified() => {}
    }
    tracing::info!("Shutting down");
    app.status.send("ServerShuttingDown", &[]);
    tokio::join!(app.players.stop_all(), app.line_ins.stop());
    app.triggers.shutdown().await;
    if app.env.haos {
        let _ = tokio::time::timeout(Duration::from_secs(3), sinks::unload_wanted(&app)).await;
    }
    // Returning would wait for threads that are stuck in PulseAudio.
    std::process::exit(0);
}
