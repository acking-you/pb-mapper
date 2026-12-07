//! Who the gateway answers: a request for this gateway by a loopback name
//! at its own port (a DNS name rebound to 127.0.0.1 is refused), from no web
//! page but one served on loopback, and, past `/health`, carrying the token.

use crate::routes::{Body, refusal};
use hyper::header::{AUTHORIZATION, HOST, HeaderMap, ORIGIN};
use hyper::{Request, Response, StatusCode};

/// A host and its port, `[::1]:47391` included; `None` for a port left out.
fn split(authority: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (name, after) = rest.split_once(']')?;
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':')?.parse().ok()?),
        };
        return Some((name, port));
    }
    match authority.rsplit_once(':') {
        Some((name, port)) => Some((name, Some(port.parse().ok()?))),
        None => Some((authority, None)),
    }
}

fn loopback(name: &str) -> bool {
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "::1"
}

/// Whether a `Host` names this gateway: a loopback name at `port`.
pub(crate) fn host_allowed(host: &str, port: u16) -> bool {
    split(host.trim()).is_some_and(|(name, given)| loopback(name) && given.unwrap_or(80) == port)
}

/// Whether an `Origin` is a page served on loopback, at any port.
pub(crate) fn origin_allowed(origin: &str) -> bool {
    let Some((scheme, authority)) = origin.trim().split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !authority.contains(['/', '@', '?', '#'])
        && split(authority).is_some_and(|(name, _)| loopback(name))
}

/// The refusal of a request not for this gateway by name, or from a web
/// page elsewhere; none for one it answers.
pub(crate) fn refuse<B>(port: u16, request: &Request<B>) -> Option<Response<Body>> {
    let mut hosts = request.headers().get_all(HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().ok(),
        (None, _) => {
            return Some(refusal(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "the request names no Host",
            ));
        }
        (Some(_), Some(_)) => {
            return Some(refusal(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "the request names more than one Host",
            ));
        }
    };
    let for_us = host.is_some_and(|host| host_allowed(host, port))
        && request
            .uri()
            .authority()
            .is_none_or(|authority| host_allowed(authority.as_str(), port));
    if !for_us {
        return Some(refusal(
            StatusCode::FORBIDDEN,
            "forbidden",
            "this gateway answers requests for 127.0.0.1, localhost or [::1] at its own port only",
        ));
    }
    let from_elsewhere = request
        .headers()
        .get_all(ORIGIN)
        .iter()
        .any(|origin| !origin.to_str().is_ok_and(origin_allowed));
    from_elsewhere.then(|| {
        refusal(
            StatusCode::FORBIDDEN,
            "forbidden",
            "this gateway answers no web page but one served on this computer's loopback",
        )
    })
}

/// Whether `headers` carry `Authorization: Bearer <token>`, once.
pub(crate) fn authorized(token: &str, headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Some((scheme, presented)) = value
        .to_str()
        .ok()
        .and_then(|value| value.trim().split_once(' '))
    else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && crate::token::matches(token, presented.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a DNS-rebinding page or another program's port would present is
    /// refused; the loopback names at this port are not.
    #[test]
    fn only_loopback_names_at_this_port_and_loopback_pages_pass() {
        for host in [
            "127.0.0.1:4739",
            "localhost:4739",
            "LOCALHOST:4739",
            "[::1]:4739",
        ] {
            assert!(host_allowed(host, 4739), "{host}");
        }
        for host in [
            "evil.example:4739",
            "localhost.evil.example:4739",
            "127.0.0.1.nip.io:4739",
            "127.0.0.1:4740",
            "127.0.0.1",
            "[::1]",
            "[::1]x:4739",
            "",
        ] {
            assert!(!host_allowed(host, 4739), "{host}");
        }
        assert!(host_allowed("localhost", 80));
        for origin in [
            "http://localhost:3000",
            "https://127.0.0.1",
            "http://[::1]:8080",
        ] {
            assert!(origin_allowed(origin), "{origin}");
        }
        for origin in [
            "null",
            "http://evil.example",
            "http://localhost.evil.example:3000",
            "file://",
            "chrome-extension://abcdef",
            "http://localhost@evil.example",
            "http://evil.example/localhost",
        ] {
            assert!(!origin_allowed(origin), "{origin}");
        }
    }
}
