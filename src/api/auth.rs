//! The optional password of the web UI.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::prelude::{Engine, BASE64_STANDARD};

use crate::config;

/// Home Assistant forwards its users from here and demands that add-ons deny everybody else.
const HOME_ASSISTANT: IpAddr = IpAddr::V4(Ipv4Addr::new(172, 30, 32, 2));

pub struct Guard {
    password: Option<String>,
    haos: bool,
    /// Name and value of the cookie that replaces the password. WebSockets send no password.
    cookie: String,
    /// Held while a password is checked, so that nobody can try many at the same time.
    // shortcut: one for everybody, so an attacker can also delay the login of others. Keep one per
    // address if that ever matters.
    checking: tokio::sync::Mutex<()>,
}

#[derive(Debug, PartialEq)]
enum Access {
    Granted,
    /// The user name does not matter.
    CheckPassword(String),
    AskForPassword,
    Forbidden,
}

impl Guard {
    pub fn new(password: Option<String>, haos: bool, port: u16) -> Self {
        Self {
            password,
            haos,
            // Cookies count for all ports of a host.
            cookie: format!("mss-{port}={}", config::new_id()),
            checking: Default::default(),
        }
    }

    fn access(&self, path: &str, peer: IpAddr, headers: &HeaderMap) -> Access {
        let peer = peer.to_canonical();
        let local = self.haos && (peer.is_loopback() || peer == HOME_ASSISTANT);
        if local || matches!(path, "/healthz" | "/api/health") {
            return Access::Granted;
        }
        if self.haos || !peer.is_loopback() {
            return Access::Forbidden;
        }
        if self.password.is_none() {
            return Access::Granted;
        }
        let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let mut cookies = text(header::COOKIE).unwrap_or_default().split(';');
        if cookies.any(|cookie| same(cookie.trim(), &self.cookie)) {
            return Access::Granted;
        }
        let password = text(header::AUTHORIZATION)
            .and_then(|login| login.strip_prefix("Basic "))
            .and_then(|login| BASE64_STANDARD.decode(login).ok())
            .and_then(|login| String::from_utf8(login).ok())
            .and_then(|login| Some(login.split_once(':')?.1.to_owned()));
        let Some(password) = password else {
            return Access::AskForPassword;
        };
        // The browser adds the password also when another web page sends the request.
        let host = text(header::HOST);
        let own = |origin: &str| origin.split_once("://").map(|(_, origin)| origin) == host;
        match headers.get(header::ORIGIN) {
            Some(origin) if !origin.to_str().is_ok_and(own) => Access::Forbidden,
            _ => Access::CheckPassword(password),
        }
    }

    fn cookie(&self, headers: &HeaderMap) -> String {
        // Only a loopback connection can reach the password branch.
        let secure = if headers
            .get("x-forwarded-proto")
            .is_some_and(|value| value == "https")
        {
            "; Secure"
        } else {
            ""
        };
        format!("{}; Path=/; HttpOnly; SameSite=Strict{secure}", self.cookie)
    }
}

/// Takes as long for a wrong guess as for a right one.
fn same(a: &str, b: &str) -> bool {
    let differences = a
        .bytes()
        .zip(b.bytes())
        .fold(0, |all, (a, b)| all | (a ^ b));
    a.len() == b.len() && std::hint::black_box(differences) == 0
}

pub async fn check(
    State(guard): State<Arc<Guard>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let access = guard.access(request.uri().path(), peer.ip(), request.headers());
    match access {
        Access::Granted => return next.run(request).await,
        Access::Forbidden => {
            let help = "Open this page in Home Assistant or through the local web listener.";
            return (StatusCode::FORBIDDEN, help).into_response();
        }
        Access::CheckPassword(given) => {
            let turn = guard.checking.lock().await;
            if guard
                .password
                .as_ref()
                .is_some_and(|password| same(&given, password))
            {
                drop(turn);
                let cookie = HeaderValue::try_from(guard.cookie(request.headers()));
                let mut response = next.run(request).await;
                if let Ok(cookie) = cookie {
                    response.headers_mut().append(header::SET_COOKIE, cookie);
                }
                return response;
            }
            tracing::warn!("Wrong password from {}", peer.ip().to_canonical());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Access::AskForPassword => {}
    }
    let ask = r#"Basic realm="MultiSendSpin", charset="UTF-8""#;
    let headers = [(header::WWW_AUTHENTICATE, ask)];
    (StatusCode::UNAUTHORIZED, headers, "Password required").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME_ASSISTANT: &str = "172.30.32.2";
    const STRANGER: &str = "192.168.1.20";
    const LOCAL: &str = "127.0.0.1";

    fn access(guard: &Guard, peer: &str, headers: &[(&'static str, &str)]) -> Access {
        at(guard, "/api/players", peer, headers)
    }

    fn at(guard: &Guard, path: &str, peer: &str, headers: &[(&'static str, &str)]) -> Access {
        let headers = headers.iter().map(|(name, value)| {
            let name = axum::http::HeaderName::from_static(name);
            (name, value.parse().unwrap())
        });
        guard.access(path, peer.parse().unwrap(), &headers.collect())
    }

    fn with_password(haos: bool) -> Guard {
        Guard::new(Some("pass:wörd".into()), haos, 8096)
    }

    #[test]
    fn without_a_password_only_loopback_can_enter_standalone() {
        let guard = Guard::new(None, false, 8096);
        assert_eq!(access(&guard, LOCAL, &[]), Access::Granted);
        assert_eq!(access(&guard, STRANGER, &[]), Access::Forbidden);
    }

    #[test]
    fn a_password_is_asked_for_and_replaced_by_a_cookie() {
        let guard = with_password(false);
        assert_eq!(access(&guard, LOCAL, &[]), Access::AskForPassword);
        // printf 'me:pass:wörd' | base64
        let login = ("authorization", "Basic bWU6cGFzczp3w7ZyZA==");
        let given = Access::CheckPassword("pass:wörd".into());
        assert_eq!(access(&guard, LOCAL, &[login]), given);
        for bad in [
            "Basic",
            "Basic %%%",
            "Basic bWU=",
            "Bearer bWU6cGFzczp3w7ZyZA==",
        ] {
            let answer = access(&guard, LOCAL, &[("authorization", bad)]);
            assert_eq!(answer, Access::AskForPassword, "{bad}");
        }
        let cookie = guard.cookie(&HeaderMap::new());
        assert!(
            cookie.ends_with("; Path=/; HttpOnly; SameSite=Strict"),
            "{cookie}"
        );
        let cookie = format!("other=1; {}", cookie.split(';').next().unwrap());
        assert_eq!(
            access(&guard, LOCAL, &[("cookie", &cookie)]),
            Access::Granted
        );
        // Another start of the program, or another one on the same host.
        let again = with_password(false);
        assert_eq!(
            access(&again, LOCAL, &[("cookie", &cookie)]),
            Access::AskForPassword
        );
        assert_eq!(
            access(&guard, LOCAL, &[("cookie", "mss-8096=")]),
            Access::AskForPassword
        );
    }

    /// A browser adds the password to requests of every web page.
    #[test]
    fn other_web_pages_cannot_use_the_password_of_the_browser() {
        let guard = with_password(false);
        let from = |origin: &str| {
            let login = ("authorization", "Basic bWU6cGFzczp3w7ZyZA==");
            access(
                &guard,
                LOCAL,
                &[login, ("host", "pi:8096"), ("origin", origin)],
            )
        };
        assert!(matches!(from("http://pi:8096"), Access::CheckPassword(_)));
        for origin in ["http://evil.example", "http://pi:8123", "null"] {
            assert_eq!(from(origin), Access::Forbidden, "{origin}");
        }
    }

    #[test]
    fn the_health_check_needs_no_password() {
        let guard = with_password(false);
        for (path, wanted) in [
            ("/healthz", Access::Granted),
            ("/api/health", Access::Granted),
            ("/api/health/more", Access::AskForPassword),
            ("/", Access::AskForPassword),
            ("/hubs/status", Access::AskForPassword),
        ] {
            assert_eq!(at(&guard, path, LOCAL, &[]), wanted, "{path}");
        }
    }

    #[test]
    fn an_add_on_is_for_home_assistant() {
        let guard = Guard::new(None, true, 8096);
        for peer in [HOME_ASSISTANT, "127.0.0.1", "::1", "::ffff:172.30.32.2"] {
            assert_eq!(access(&guard, peer, &[]), Access::Granted, "{peer}");
        }
        assert_eq!(access(&guard, STRANGER, &[]), Access::Forbidden);
        let guard = with_password(true);
        assert_eq!(access(&guard, HOME_ASSISTANT, &[]), Access::Granted);
        assert_eq!(access(&guard, STRANGER, &[]), Access::Forbidden);
    }

    #[test]
    fn credentials_are_not_accepted_over_direct_network_http() {
        let login = ("authorization", "Basic bWU6cGFzczp3w7ZyZA==");
        for haos in [false, true] {
            let guard = with_password(haos);
            assert_eq!(access(&guard, STRANGER, &[login]), Access::Forbidden);
        }
        let guard = with_password(false);
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(guard.cookie(&headers).ends_with("; Secure"));
    }
}
