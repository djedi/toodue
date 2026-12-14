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

/// Hard cap on tracked keys. Past it, finished windows are swept (at most every few seconds);
/// if it's still full, new keys aren't tracked (fail open) so a flood of distinct sources can't
/// exhaust memory or lock out everyone, while keys already being limited stay limited.
const MAX_KEYS: usize = 100_000;
const SWEEP_EVERY: Duration = Duration::from_secs(5);

fn windows() -> &'static Mutex<Windows> {
    static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
    WINDOWS.get_or_init(Default::default)
}

/// Counts a hit for `key` under `limit`; `false` once the key is over the limit for the
/// current window.
pub fn allow(limit: &Limit, key: &str) -> bool {
    static LAST_SWEEP: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    let mut map = windows().lock().unwrap();
    let key = (limit.name, key.to_string());
    if !map.contains_key(&key) && map.len() >= MAX_KEYS {
        let mut last = LAST_SWEEP.lock().unwrap();
        if last.is_none_or(|t| now.duration_since(t) >= SWEEP_EVERY) {
            *last = Some(now);
            map.retain(|(name, _), (start, _)| {
                now.duration_since(*start) < limit_window(name).unwrap_or(Duration::ZERO)
            });
        }
    }
    // Still full: untracked sources share one overflow budget per limit, so they stay metered.
    let key = if !map.contains_key(&key) && map.len() >= MAX_KEYS {
        (limit.name, "\u{0}overflow".to_string())
    } else {
        key
    };
    let max = if key.1 == "\u{0}overflow" { limit.max.saturating_mul(10) } else { limit.max };
    let entry = map.entry(key).or_insert((now, 0));
    if now.duration_since(entry.0) >= limit.window {
        *entry = (now, 0);
    }
    entry.1 += 1;
    entry.1 <= max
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

/// Fixed-size key for an email address, so long inputs can't grow the limiter's memory.
pub fn email_key(email: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(email.as_bytes())[..16])
}

/// Whether to believe `X-Forwarded-For`: only when TooDue runs behind a reverse proxy that sets
/// it (Caddy in production) and `TRUST_PROXY_HEADERS=1` says so. Otherwise a direct caller
/// could pick its own rate-limit bucket.
pub fn trust_proxy_headers() -> bool {
    static TRUST: OnceLock<bool> = OnceLock::new();
    *TRUST.get_or_init(|| {
        std::env::var("TRUST_PROXY_HEADERS").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// The client's address: with trusted proxy headers, the last `X-Forwarded-For` hop (the one
/// our reverse proxy saw); otherwise the TCP peer.
#[derive(Clone, Debug)]
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let forwarded = trust_proxy_headers()
            .then(|| parts.headers.get("x-forwarded-for"))
            .flatten()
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
