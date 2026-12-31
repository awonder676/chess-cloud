//! Keeps websites that are open in a browser on this computer away from Talon's local server.
//!
//! Browsers let any page open a websocket to, or send simple requests to, 127.0.0.1. They do say
//! which page is asking, and which name it used for this server.
use axum::http::{header, HeaderMap, StatusCode};

fn host_of(origin: &str) -> &str {
    origin.split_once("://").map_or(origin, |(_, host)| host)
}

fn is_this_computer(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    ["127.0.0.1", "localhost", "[::1]"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// `loopback` says whether the server listens on this computer only. `extra` holds the origins
/// the user allowed with ALLOWED_ORIGIN.
pub fn check(headers: &HeaderMap, loopback: bool, extra: &str) -> Result<(), StatusCode> {
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap_or("?"));
    let host = text(header::HOST);
    // A foreign name that leads to this computer is how a website would pass for Talon itself.
    if loopback && host.is_some_and(|h| !is_this_computer(h)) {
        return Err(StatusCode::FORBIDDEN);
    }
    match text(header::ORIGIN) {
        None => Ok(()), // Not a web page.
        Some(origin)
            if is_this_computer(host_of(origin))
                || Some(host_of(origin)) == host
                || extra.split(',').any(|o| o.trim() == origin) =>
        {
            Ok(())
        }
        Some(_) => Err(StatusCode::FORBIDDEN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(host: &str, origin: Option<&str>, loopback: bool, extra: &str) -> bool {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, host.parse().unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, o.parse().unwrap());
        }
        check(&h, loopback, extra).is_ok()
    }

    #[test]
    fn talon_and_other_programs_are_let_in() {
        for origin in [None, Some("http://127.0.0.1:8787"), Some("http://localhost:9000")] {
            assert!(allowed("127.0.0.1:8788", origin, true, ""), "{origin:?}");
        }
        assert!(allowed("[::1]:8787", Some("http://[::1]:8787"), true, ""));
        // A server set up on another computer on purpose.
        assert!(allowed("chess.lan:8787", Some("http://chess.lan:8787"), false, ""));
        assert!(allowed("127.0.0.1:8787", Some("https://my.site"), true, "https://a.b, https://my.site"));
    }

    #[test]
    fn websites_are_kept_out() {
        for origin in ["https://evil.example", "null", "http://127.0.0.1.evil.example", "http://localhost.evil.example:80"] {
            assert!(!allowed("127.0.0.1:8787", Some(origin), true, ""), "{origin}");
        }
        assert!(!allowed("evil.example:8787", Some("http://evil.example:8787"), true, ""));
        assert!(!allowed("evil.example:8787", None, true, ""));
    }
}
