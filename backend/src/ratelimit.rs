//! In-process rate limits for unauthenticated endpoints (sign-in, sign-up, OAuth client
//! registration). Fixed windows per key, kept in memory: limits reset on restart, which is fine
//! for slowing down guessing and floods from a single source.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;

use crate::error::ApiError;

/// A named limit: at most `max` hits per `window` for each key.
pub struct Limit {
    pub name: &'static str,
    pub max: u32,
    pub window: Duration,
}

pub const LOGIN_PER_IP: Limit = Limit { name: "login-ip", max: 20, window: Duration::from_secs(600) };
pub const LOGIN_PER_EMAIL: Limit = Limit { name: "login-email", max: 10, window: Duration::from_secs(600) };
pub const REGISTER_PER_IP: Limit = Limit { name: "register-ip", max: 10, window: Duration::from_secs(3600) };
pub const OAUTH_REGISTER_PER_IP: Limit =
    Limit { name: "oauth-register-ip", max: 20, window: Duration::from_secs(3600) };

type Windows = HashMap<(&'static str, String), (Instant, u32)>;

fn windows() -> &'static Mutex<Windows> {
    static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
    WINDOWS.get_or_init(Default::default)
}

/// Counts a hit for `key` under `limit`; `false` once the key is over the limit for the
/// current window.
pub fn allow(limit: &Limit, key: &str) -> bool {
    let now = Instant::now();
    let mut map = windows().lock().unwrap();
    if map.len() > 50_000 {
        // Bound memory under a flood of distinct keys: drop finished windows.
        map.retain(|(name, _), (start, _)| {
            now.duration_since(*start) < limit_window(name).unwrap_or(Duration::ZERO)
        });
    }
    let entry = map.entry((limit.name, key.to_string())).or_insert((now, 0));
    if now.duration_since(entry.0) >= limit.window {
        *entry = (now, 0);
    }
    entry.1 += 1;
    entry.1 <= limit.max
}

fn limit_window(name: &str) -> Option<Duration> {
    [&LOGIN_PER_IP, &LOGIN_PER_EMAIL, &REGISTER_PER_IP, &OAUTH_REGISTER_PER_IP]
        .into_iter()
        .find(|l| l.name == name)
        .map(|l| l.window)
}

/// `allow`, as an API error for handlers.
pub fn check(limit: &Limit, key: &str) -> Result<(), ApiError> {
    if allow(limit, key) {
        Ok(())
    } else {
        Err(ApiError::too_many_requests())
    }
}

/// The client's address: the last `X-Forwarded-For` hop (the one our reverse proxy saw),
/// else the TCP peer.
#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let forwarded = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .map(str::trim)
            .and_then(|v| v.parse::<IpAddr>().ok());
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| addr.ip());
        let ip = forwarded.or(peer).map_or_else(|| "unknown".to_string(), |ip| ip.to_string());
        Ok(ClientIp(ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_the_limit_and_keys_are_independent() {
        let limit = Limit { name: "test-limit", max: 3, window: Duration::from_secs(60) };
        for _ in 0..3 {
            assert!(allow(&limit, "1.2.3.4"));
        }
        assert!(!allow(&limit, "1.2.3.4"));
        assert!(allow(&limit, "5.6.7.8"));
    }
}
