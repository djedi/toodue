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
    /// Shared budget for keys that arrive while the table is full; never above `max`, so no
    /// source or email gets more than its advertised quota.
    pub overflow_max: u32,
}

pub const LOGIN_PER_IP: Limit =
    Limit { name: "login-ip", max: 20, window: Duration::from_secs(600), overflow_max: 20 };
pub const LOGIN_PER_EMAIL: Limit =
    Limit { name: "login-email", max: 10, window: Duration::from_secs(600), overflow_max: 10 };
pub const REGISTER_PER_IP: Limit =
    Limit { name: "register-ip", max: 10, window: Duration::from_secs(3600), overflow_max: 10 };
pub const OAUTH_REGISTER_PER_IP: Limit =
    Limit { name: "oauth-register-ip", max: 20, window: Duration::from_secs(3600), overflow_max: 20 };

#[derive(Default)]
struct Table {
    keys: HashMap<String, (Instant, u32)>,
    last_sweep: Option<Instant>,
}

type Windows = HashMap<&'static str, Table>;

/// Hard cap on tracked keys per limit, so one endpoint's flood can't crowd out another's. Past
/// it, finished windows are swept (at most every few seconds); if the limit's table is still
/// full, new keys share one overflow budget for that limit, so they stay metered.
const MAX_KEYS_PER_LIMIT: usize = 50_000;
const SWEEP_EVERY: Duration = Duration::from_secs(5);
const OVERFLOW: &str = "\u{0}overflow";

fn windows() -> &'static Mutex<Windows> {
    static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
    WINDOWS.get_or_init(Default::default)
}

/// Counts a hit for `key` under `limit`; `false` once the key is over the limit for the
/// current window.
pub fn allow(limit: &Limit, key: &str) -> bool {
    let now = Instant::now();
    let mut all = windows().lock().unwrap();
    let table = all.entry(limit.name).or_default();
    if !table.keys.contains_key(key) && table.keys.len() >= MAX_KEYS_PER_LIMIT {
        if table.last_sweep.is_none_or(|t| now.duration_since(t) >= SWEEP_EVERY) {
            table.last_sweep = Some(now);
            table.keys.retain(|_, (start, _)| now.duration_since(*start) < limit.window);
        }
    }
    let (key, max) = if !table.keys.contains_key(key) && table.keys.len() >= MAX_KEYS_PER_LIMIT {
        (OVERFLOW, limit.overflow_max)
    } else {
        (key, limit.max)
    };
    let entry = table.keys.entry(key.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0) >= limit.window {
        *entry = (now, 0);
    }
    entry.1 += 1;
    entry.1 <= max
}

/// `allow`, as an API error for handlers.
pub fn check(limit: &Limit, key: &str) -> Result<(), ApiError> {
    if allow(limit, key) {
        Ok(())
    } else {
        Err(ApiError::too_many_requests())
    }
}

/// IPv6 clients usually get a whole /64 and can rotate addresses within it, so they're
/// limited per /64; IPv4 per address.
fn source_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        IpAddr::V6(v6) => v6.to_ipv4_mapped().unwrap().to_string(),
        IpAddr::V4(v4) => v4.to_string(),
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
        Ok(client_ip(parts, trust_proxy_headers()))
    }
}

fn client_ip(parts: &Parts, trust_forwarded: bool) -> ClientIp {
    // The proxy's own hop is the last value of the last X-Forwarded-For field.
    let forwarded = trust_forwarded
        .then(|| parts.headers.get_all("x-forwarded-for").iter().next_back())
        .flatten()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(str::trim)
        .and_then(|v| v.parse::<IpAddr>().ok());
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    ClientIp(forwarded.or(peer).map_or_else(|| "unknown".to_string(), source_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_the_limit_and_keys_are_independent() {
        let limit = Limit { name: "test-limit", max: 3, window: Duration::from_secs(60), overflow_max: 3 };
        for _ in 0..3 {
            assert!(allow(&limit, "1.2.3.4"));
        }
        assert!(!allow(&limit, "1.2.3.4"));
        assert!(allow(&limit, "5.6.7.8"));
    }

    #[test]
    fn forwarded_for_counts_only_when_trusted() {
        let (mut parts, ()) = axum::http::Request::builder()
            .header("x-forwarded-for", "203.0.113.1")
            .header("x-forwarded-for", "198.51.100.9, 203.0.113.7")
            .body(())
            .unwrap()
            .into_parts();
        parts
            .extensions
            .insert(ConnectInfo::<SocketAddr>("192.0.2.5:4000".parse().unwrap()));
        assert_eq!(client_ip(&parts, true).0, "203.0.113.7");
        assert_eq!(client_ip(&parts, false).0, "192.0.2.5");
    }

    #[test]
    fn ipv6_sources_share_their_64() {
        let a: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        assert_eq!(source_key(a), source_key(b));
        assert_eq!(source_key("::ffff:1.2.3.4".parse().unwrap()), "1.2.3.4");
    }
}
