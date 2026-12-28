//! The optional password of the web UI.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::prelude::{Engine, BASE64_STANDARD};
use parking_lot::Mutex;

use crate::config;
use crate::env::ANY;

/// Home Assistant forwards its users from here and demands that add-ons deny everybody else.
const HOME_ASSISTANT: IpAddr = IpAddr::V4(Ipv4Addr::new(172, 30, 32, 2));

pub struct Guard {
    password: Option<String>,
    haos: bool,
    proxy: Option<Ipv4Addr>,
    /// Who was sent away, to log everybody only once.
    refused: Mutex<HashSet<IpAddr>>,
    /// Name and value of the cookie that replaces the password. WebSockets send no password.
    cookie: String,
    failed: Mutex<HashMap<IpAddr, Instant>>,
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
    pub fn new(password: Option<String>, haos: bool, port: u16, proxy: Option<Ipv4Addr>) -> Self {
        Self {
            password,
            haos,
            proxy,
            refused: Mutex::default(),
            // Cookies count for all ports of a host.
            cookie: format!("mss-{port}={}", config::new_id()),
            failed: Mutex::default(),
        }
    }

    /// This computer, or the proxy on another one. Only they may tell who the visitor is.
    fn is_proxy(&self, peer: IpAddr) -> bool {
        peer.is_loopback() || self.proxy.is_some_and(|proxy| peer == proxy)
    }

    /// Who gets as far as the password. Other computers count only if there is one.
    fn trusts(&self, peer: IpAddr) -> bool {
        peer.is_loopback()
            || self.password.is_some() && (self.proxy == Some(ANY) || self.is_proxy(peer))
    }

    fn access(&self, path: &str, peer: IpAddr, headers: &HeaderMap) -> Access {
        let peer = peer.to_canonical();
        let local = self.haos && (peer.is_loopback() || peer == HOME_ASSISTANT);
        if local || matches!(path, "/healthz" | "/api/health") {
            return Access::Granted;
        }
        if self.haos || !self.trusts(peer) {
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
        Access::CheckPassword(password)
    }

    fn password_client(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        if !self.is_proxy(peer) {
            return peer;
        }
        headers
            .get("x-real-ip")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<IpAddr>().ok())
            .map_or(peer, |ip| ip.to_canonical())
    }

    fn check_password(&self, ip: IpAddr, given: &str, now: Instant) -> StatusCode {
        let mut failed = self.failed.lock();
        if failed.get(&ip).is_some_and(|until| *until > now) {
            return StatusCode::TOO_MANY_REQUESTS;
        }
        if self
            .password
            .as_ref()
            .is_some_and(|password| same(given, password))
        {
            return StatusCode::OK;
        }
        failed.retain(|_, until| *until > now);
        if failed.len() >= 1024 {
            if let Some(oldest) = failed
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(ip, _)| *ip)
            {
                failed.remove(&oldest);
            }
        }
        failed.insert(ip, now + Duration::from_secs(1));
        StatusCode::UNAUTHORIZED
    }

    fn cookie(&self, headers: &HeaderMap) -> String {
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

fn same_origin(method: &Method, path: &str, ingress: bool, headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let site = text("sec-fetch-site");
    let sensitive = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        || path.starts_with("/hubs/");
    if sensitive && site.is_some_and(|site| site != "same-origin") {
        return false;
    }
    // Ingress may replace Host. Browsers supply same-origin Fetch Metadata before forwarding.
    if ingress && site == Some("same-origin") {
        return true;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    // The proxy in front of Home Assistant may not name the scheme.
    if ingress {
        let origin = origin.to_str().ok().and_then(|text| text.split_once("://"));
        return origin
            .zip(text("host"))
            .is_some_and(|((_, origin), host)| origin.eq_ignore_ascii_case(host));
    }
    let proto = if text("x-forwarded-proto") == Some("https") {
        "https"
    } else {
        "http"
    };
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| {
            origin
                .to_str()
                .is_ok_and(|origin| origin.eq_ignore_ascii_case(&format!("{proto}://{host}")))
        })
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
    let ip = peer.ip().to_canonical();
    let ingress = guard.haos && ip == HOME_ASSISTANT;
    let access = if same_origin(
        request.method(),
        request.uri().path(),
        ingress,
        request.headers(),
    ) {
        guard.access(request.uri().path(), ip, request.headers())
    } else {
        Access::Forbidden
    };
    match access {
        Access::Granted => return next.run(request).await,
        Access::Forbidden => {
            if !guard.haos && !guard.trusts(ip) && guard.refused.lock().insert(ip) {
                tracing::warn!(
                    "Refused {ip}: only TRUSTED_PROXY may open the web UI from another computer"
                );
            }
            let help =
                "Open this page in Home Assistant, through the trusted proxy or on this computer.";
            return (StatusCode::FORBIDDEN, help).into_response();
        }
        Access::CheckPassword(given) => {
            let client = guard.password_client(ip, request.headers());
            let status = guard.check_password(client, &given, Instant::now());
            if status == StatusCode::OK {
                let cookie = HeaderValue::try_from(guard.cookie(request.headers()));
                let mut response = next.run(request).await;
                if let Ok(cookie) = cookie {
                    response.headers_mut().append(header::SET_COOKIE, cookie);
                }
                return response;
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                return (status, [(header::RETRY_AFTER, "1")]).into_response();
            }
            tracing::warn!("Wrong password from {client}");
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
        let headers = headers.collect();
        if !same_origin(
            &Method::GET,
            path,
            guard.haos && peer == HOME_ASSISTANT,
            &headers,
        ) {
            return Access::Forbidden;
        }
        guard.access(path, peer.parse().unwrap(), &headers)
    }

    fn with_password(haos: bool) -> Guard {
        Guard::new(Some("pass:wörd".into()), haos, 8096, None)
    }

    #[test]
    fn without_a_password_only_loopback_can_enter_standalone() {
        let guard = Guard::new(None, false, 8096, None);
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
        let guard = Guard::new(None, true, 8096, None);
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

    #[test]
    fn only_the_trusted_proxy_may_come_from_another_computer() {
        const PROXY: &str = "192.0.2.5";
        let proxy = Some(PROXY.parse().unwrap());
        let guard = Guard::new(Some("pass:wörd".into()), false, 8096, proxy);
        let login = ("authorization", "Basic bWU6cGFzczp3w7ZyZA==");
        let cookie = ("cookie", guard.cookie.as_str());
        let given = Access::CheckPassword("pass:wörd".into());
        for peer in [PROXY, "::ffff:192.0.2.5", LOCAL] {
            assert_eq!(access(&guard, peer, &[]), Access::AskForPassword, "{peer}");
            assert_eq!(access(&guard, peer, &[login]), given, "{peer}");
            assert_eq!(access(&guard, peer, &[cookie]), Access::Granted, "{peer}");
        }
        for claim in [("x-real-ip", PROXY), ("x-forwarded-for", PROXY), cookie] {
            let answer = access(&guard, STRANGER, &[login, claim]);
            assert_eq!(answer, Access::Forbidden, "{claim:?}");
        }
        // Whoever forgets the password must not open the page to the network.
        let guard = Guard::new(None, false, 8096, proxy);
        assert_eq!(access(&guard, PROXY, &[]), Access::Forbidden);
        assert_eq!(access(&guard, LOCAL, &[]), Access::Granted);
        // An add-on is for Home Assistant, whatever the setting says.
        let guard = Guard::new(Some("pass:wörd".into()), true, 8096, proxy);
        assert_eq!(access(&guard, PROXY, &[login]), Access::Forbidden);
    }

    #[test]
    fn without_the_restriction_everybody_needs_the_password() {
        let guard = Guard::new(Some("pass:wörd".into()), false, 8096, Some(ANY));
        let login = ("authorization", "Basic bWU6cGFzczp3w7ZyZA==");
        assert_eq!(access(&guard, STRANGER, &[]), Access::AskForPassword);
        let given = Access::CheckPassword("pass:wörd".into());
        assert_eq!(access(&guard, STRANGER, &[login]), given);
        // Anybody could invent an address here to try more passwords.
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.7"));
        let stranger = STRANGER.parse().unwrap();
        assert_eq!(guard.password_client(stranger, &headers), stranger);
        let guard = Guard::new(None, false, 8096, Some(ANY));
        assert_eq!(access(&guard, STRANGER, &[]), Access::Forbidden);
    }

    #[test]
    fn the_trusted_proxy_tells_who_gave_a_wrong_password() {
        let proxy = Ipv4Addr::new(192, 0, 2, 5);
        let guard = Guard::new(Some("pass:wörd".into()), false, 8096, Some(proxy));
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.7"));
        let client: IpAddr = "198.51.100.7".parse().unwrap();
        assert_eq!(guard.password_client(proxy.into(), &headers), client);
        let stranger = STRANGER.parse().unwrap();
        assert_eq!(guard.password_client(stranger, &headers), stranger);
    }

    #[test]
    fn authenticated_mutations_and_websockets_require_the_browser_origin() {
        let guard = with_password(false);
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("audio.example:8443"));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&guard.cookie).unwrap(),
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://audio.example:9443"),
        );
        assert_eq!(
            guard.access("/api/players", LOCAL.parse().unwrap(), &headers),
            Access::Granted
        );
        assert!(!same_origin(&Method::POST, "/api/players", false, &headers));
        assert!(!same_origin(&Method::GET, "/hubs/logs", false, &headers));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://audio.example:8443"),
        );
        assert!(same_origin(&Method::POST, "/api/players", false, &headers));
        assert!(same_origin(&Method::GET, "/hubs/logs", false, &headers));
        headers.remove(header::ORIGIN);
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert!(!same_origin(&Method::POST, "/api/players", true, &headers));
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(same_origin(&Method::GET, "/hubs/status", true, &headers));
    }

    #[test]
    fn ingress_needs_the_same_host_but_not_the_scheme() {
        // Browsers send no Fetch Metadata with WebSockets, and not every proxy names the scheme.
        let from = |origin: &'static str, ingress| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_static("home.example"));
            headers.insert("x-forwarded-proto", HeaderValue::from_static("http"));
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
            same_origin(&Method::GET, "/hubs/status", ingress, &headers)
        };
        assert!(from("https://home.example", true));
        assert!(from("http://home.example", true));
        assert!(!from("https://other.example", true));
        assert!(!from("https://home.example:8443", true));
        assert!(!from("null", true));
        assert!(!from("https://home.example", false));
    }

    #[test]
    fn failed_password_cooldowns_are_local_to_each_proxy_client() {
        let guard = with_password(false);
        let via = LOCAL.parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("192.0.2.1"));
        let first = guard.password_client(via, &headers);
        headers.insert("x-real-ip", HeaderValue::from_static("192.0.2.2"));
        let other = guard.password_client(via, &headers);
        let now = Instant::now();
        assert_eq!(
            guard.check_password(first, "wrong", now),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            guard.check_password(first, "wrong", now),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            guard.check_password(other, "pass:wörd", now),
            StatusCode::OK
        );
        assert_eq!(
            guard.check_password(first, "pass:wörd", now + Duration::from_secs(1)),
            StatusCode::OK
        );
    }
}
