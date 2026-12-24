//! Phase 0: plays one Sendspin group on several PulseAudio sinks.
//! The environment variable VOLUME sets the start volume, 0 to 100.

const USAGE: &str = "usage: multisendspin SERVER_URL CODEC BIT_DEPTH DATA_DIR SINK...";

mod player;

use player::session::{self, Settings};
use sendspin::protocol::messages::AudioFormatSpec;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, codec, bit_depth, data_dir, sinks @ ..] = args.as_slice() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    // Quiet by default, real amplifiers may be connected.
    let volume = std::env::var("VOLUME").map_or(20, |v| v.parse().expect("VOLUME is 0 to 100"));
    let bit_depth = bit_depth.parse().expect("BIT_DEPTH is a number");
    let mut players = tokio::task::JoinSet::new();
    for sink in sinks {
        let settings = Settings {
            name: sink.clone(),
            server: server.clone(),
            sink: sink.clone(),
            data_dir: std::path::Path::new(data_dir).join(sink),
            format: AudioFormatSpec {
                codec: codec.clone(),
                channels: 2,
                sample_rate: 48_000,
                bit_depth,
            },
            volume,
        };
        let sink = sink.clone();
        players.spawn(async move { (sink, session::run(settings).await) });
    }
    while let Some(ended) = players.join_next().await {
        match ended {
            Ok((sink, Ok(()))) => tracing::info!("{sink}: connection closed"),
            Ok((sink, Err(error))) => tracing::error!("{sink}: {error}"),
            Err(panic) => tracing::error!("player crashed: {panic}"),
        }
    }
}
