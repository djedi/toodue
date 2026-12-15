//! OAuth 2.1 authorization server for MCP clients.
//!
//! Implements what the MCP authorization spec expects: protected resource and
//! authorization server metadata, dynamic client registration (plus URL-based
//! client ID metadata documents), authorization code + PKCE (S256 only),
//! rotating refresh tokens, and revocation. SowaHabit uses a reserved confidential client.
//! The consent screen itself lives in the SPA at `/connect`.

use std::collections::HashMap;
use std::net::IpAddr;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Any, Transaction};

use crate::auth::{hash_token, now_iso, random_token, SessionUser};
use crate::error::{ApiError, ApiResult};
use crate::models::User;
use crate::AppState;

mod sowahabit;
pub use sowahabit::{SowahabitSecret, SCOPE as SOWAHABIT_SCOPE};

pub const SCOPES: [&str; 3] = ["read", "write", "delete"];
const ACCESS_TOKEN_SECS: i64 = 3600;
const REFRESH_TOKEN_DAYS: i64 = 90;
const REQUEST_SECS: i64 = 15 * 60;
const CODE_SECS: i64 = 5 * 60;

fn iso_in(d: Duration) -> String {
    (Utc::now() + d)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Public origin of this server, e.g. `https://app.toodue.com`. `PUBLIC_URL` wins;
/// otherwise it is derived from the (possibly proxied) request.
pub fn base_url(headers: &HeaderMap) -> String {
    base_url_from(
        headers,
        std::env::var("PUBLIC_URL").ok().as_deref(),
        crate::ratelimit::trust_proxy_headers(),
    )
}

/// `PUBLIC_URL` when set; otherwise the request's host and scheme. X-Forwarded-* only count
/// behind a proxy we were told to trust, or anyone could point OAuth discovery at their host.
fn base_url_from(headers: &HeaderMap, public_url: Option<&str>, trusted: bool) -> String {
    if let Some(url) = public_url.filter(|s| !s.is_empty()) {
        return url.trim_end_matches('/').to_string();
    }
    let get = |name: &str| {
        if name.starts_with("x-forwarded-") && !trusted {
            return None;
        }
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let host = get("x-forwarded-host")
        .or_else(|| get("host"))
        .unwrap_or_else(|| "localhost:8080".into());
    let proto = get("x-forwarded-proto").unwrap_or_else(|| {
        if is_loopback_host(host.split(':').next().unwrap_or("")) {
            "http".into()
        } else {
            "https".into()
        }
    });
    format!("{proto}://{host}")
}

pub fn mcp_url(headers: &HeaderMap) -> String {
    format!("{}/mcp", base_url(headers))
}

pub fn resource_metadata_url(headers: &HeaderMap) -> String {
    format!(
        "{}/.well-known/oauth-protected-resource/mcp",
        base_url(headers)
    )
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

fn valid_client_uri(uri: &str) -> bool {
    Url::parse(uri).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some())
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                // Carrier-grade NAT (100.64.0.0/10)
                || (a == 100 && (64..=127).contains(&b))
                // "This network" (0.0.0.0/8), IETF protocol assignments (192.0.0.0/24),
                // benchmarking (198.18.0.0/15), and reserved (240.0.0.0/4)
                || a == 0
                || (a == 192 && b == 0 && v4.octets()[2] == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local (fc00::/7), link-local (fe80::/10), deprecated site-local
                // (fec0::/10), local-use NAT64 (64:ff9b:1::/48), documentation (2001:db8::/32)
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xffc0) == 0xfec0
                || (seg0 == 0x64 && v6.segments()[1] == 0xff9b && v6.segments()[2] == 1)
                || (seg0 == 0x2001 && v6.segments()[1] == 0xdb8)
        }
    }
}

fn is_disallowed_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = lower.trim_matches(['[', ']']).parse::<IpAddr>() {
        return is_disallowed_ip(ip);
    }
    false
}

/// Normalizes a space-separated scope string to known scopes in canonical order.
pub fn parse_scope(scope: &str) -> Vec<&'static str> {
    let wanted: Vec<&str> = scope.split_whitespace().collect();
    SCOPES
        .iter()
        .copied()
        .filter(|s| wanted.contains(s))
        .collect()
}

/* ---------- metadata ---------- */

pub async fn protected_resource_metadata(headers: HeaderMap) -> Json<Value> {
    let base = base_url(&headers);
    Json(json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [base],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "TooDue",
        "resource_documentation": "https://docs.toodue.com/mcp.html",
    }))
}

pub async fn authorization_server_metadata(headers: HeaderMap) -> Json<Value> {
    let base = base_url(&headers);
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "scopes_supported": SCOPES,
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "revocation_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "client_id_metadata_document_supported": true,
        "service_documentation": "https://docs.toodue.com/mcp.html",
    }))
}

/* ---------- errors ---------- */

/// RFC 6749 style error body (`{"error": "...", "error_description": "..."}`).
pub struct OAuthError(StatusCode, &'static str, String);

impl OAuthError {
    fn bad(code: &'static str, desc: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, code, desc.into())
    }
}

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        (
            self.0,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "error": self.1, "error_description": self.2 })),
        )
            .into_response()
    }
}

impl From<sqlx::Error> for OAuthError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("database error: {e}");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "internal error".into(),
        )
    }
}

/* ---------- clients ---------- */

/// Redirect URIs must be https, http on a loopback host (native apps), or a
/// private-use app scheme such as `cursor://`. Fragments are never allowed.
pub fn valid_redirect_uri(uri: &str) -> bool {
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    if url.fragment().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => url.host_str().is_some_and(is_loopback_host),
        "javascript" | "data" | "file" | "vbscript" | "blob" | "about" | "ftp" | "ws" | "wss" => {
            false
        }
        _ => true,
    }
}

/// Exact match, except loopback redirects may use any port (RFC 8252 §7.3).
pub fn redirect_matches(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(a), Ok(b)) = (Url::parse(registered), Url::parse(requested)) else {
        return false;
    };
    a.scheme() == "http"
        && b.scheme() == "http"
        && a.host_str().is_some_and(is_loopback_host)
        && a.host_str() == b.host_str()
        && a.path() == b.path()
        && a.query() == b.query()
}

#[derive(Deserialize)]
pub struct RegisterBody {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    client_uri: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

pub async fn register(
    State(st): State<AppState>,
    crate::ratelimit::ClientIp(ip): crate::ratelimit::ClientIp,
    Json(b): Json<RegisterBody>,
) -> Result<(StatusCode, Json<Value>), OAuthError> {
    if !crate::ratelimit::allow(&crate::ratelimit::OAUTH_REGISTER_PER_IP, &ip) {
        return Err(OAuthError(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "too many client registrations, try again later".into(),
        ));
    }
    if b.redirect_uris.is_empty() || b.redirect_uris.len() > 10 {
        return Err(OAuthError::bad(
            "invalid_redirect_uri",
            "between 1 and 10 redirect_uris are required",
        ));
    }
    // Registration is anonymous: keep what each row can store small.
    if b.redirect_uris.iter().chain(&b.client_uri).any(|u| u.len() > 2048) {
        return Err(OAuthError::bad(
            "invalid_client_metadata",
            "URIs must be at most 2048 bytes",
        ));
    }
    if let Some(bad) = b.redirect_uris.iter().find(|u| !valid_redirect_uri(u)) {
        return Err(OAuthError::bad(
            "invalid_redirect_uri",
            format!("redirect URI not allowed: {bad}"),
        ));
    }
    let name = clean_name(b.client_name.as_deref());
    if b.scope.as_deref().is_some_and(sowahabit::reserves_scope) {
        return Err(OAuthError::bad(
            "invalid_scope",
            "unsupported scope requested",
        ));
    }
    if sowahabit::reserved_metadata(b.client_id.as_deref(), &name, &b.redirect_uris) {
        return Err(OAuthError::bad(
            "invalid_client_metadata",
            "client metadata is reserved",
        ));
    }
    let client_uri = b.client_uri.filter(|u| valid_client_uri(u));
    let client_id = format!("tdc_{}", &random_token()[..32]);
    sqlx::query(&*crate::db::sql(
        "INSERT INTO oauth_clients (id, name, client_uri, redirect_uris) VALUES (?, ?, ?, ?)",
    ))
    .bind(&client_id)
    .bind(&name)
    .bind(&client_uri)
    .bind(serde_json::to_string(&b.redirect_uris).unwrap_or_default())
    .execute(&st.db.pool)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(registration_response(
            &client_id,
            &name,
            client_uri.as_deref(),
            &b.redirect_uris,
        )),
    ))
}

/// RFC 7591 response. Absent metadata is omitted rather than sent as null;
/// strict clients reject null values.
fn registration_response(
    client_id: &str,
    name: &str,
    client_uri: Option<&str>,
    redirect_uris: &[String],
) -> Value {
    let mut body = json!({
        "client_id": client_id,
        "client_id_issued_at": Utc::now().timestamp(),
        "client_name": name,
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "scope": SCOPES.join(" "),
    });
    if let Some(uri) = client_uri {
        body["client_uri"] = json!(uri);
    }
    body
}

fn clean_name(name: Option<&str>) -> String {
    let name: String = name
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Unnamed MCP client".into()
    } else {
        name.to_string()
    }
}

struct Client {
    id: String,
    redirect_uris: Vec<String>,
}

async fn load_client(st: &AppState, client_id: &str) -> Result<Option<Client>, String> {
    if client_id.starts_with("https://") {
        return fetch_metadata_document(st, client_id).await.map(Some);
    }
    let row: Option<(String, String)> = sqlx::query_as(&*crate::db::sql(
        "SELECT id, redirect_uris FROM oauth_clients WHERE id = ?",
    ))
    .bind(client_id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.map(|(id, uris)| Client {
        id,
        redirect_uris: serde_json::from_str(&uris).unwrap_or_default(),
    }))
}

/// Client ID Metadata Documents: the client_id is an https URL serving the
/// client's registration JSON. The fetched copy is cached in oauth_clients so
/// grants can reference it.
async fn fetch_metadata_document(st: &AppState, client_id: &str) -> Result<Client, String> {
    let url = Url::parse(client_id).map_err(|_| "invalid client_id URL".to_string())?;
    if url.scheme() != "https" || url.path() == "/" || url.fragment().is_some() {
        return Err("client_id URL must be https with a path".into());
    }
    let Some(host) = url.host_str() else {
        return Err("client_id URL must have a host".into());
    };
    if is_disallowed_host(host) {
        return Err("client_id URL host is not allowed".into());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    // IP literals (host_str() keeps IPv6 brackets) need no lookup; names are resolved once here.
    let literal = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .ok();
    let addrs: Vec<std::net::SocketAddr> = match literal {
        Some(ip) => vec![std::net::SocketAddr::new(ip, port)],
        None => tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| "timed out resolving client metadata host".to_string())?
        .map_err(|_| "could not resolve client metadata host".to_string())?
        .collect(),
    };
    if addrs.is_empty() {
        return Err("could not resolve client metadata host".into());
    }
    if addrs.iter().any(|a| is_disallowed_ip(a.ip())) {
        return Err("client_id URL resolves to a disallowed address".into());
    }
    // Connect only to the addresses checked above (no second DNS lookup that could answer
    // differently), never through a proxy, and never follow redirects.
    let mut builder = reqwest::Client::builder();
    if literal.is_none() {
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    let client = builder
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|_| "could not build HTTP client".to_string())?;
    let mut res = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("could not fetch client metadata: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("client metadata returned {}", res.status()));
    }
    const MAX_DOC_BYTES: usize = 16 * 1024;
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len().saturating_add(chunk.len()) > MAX_DOC_BYTES {
            return Err("client metadata document is too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| "client metadata is not JSON")?;
    if doc["client_id"].as_str() != Some(client_id) {
        return Err("client metadata client_id does not match".into());
    }
    let redirect_uris: Vec<String> = doc["redirect_uris"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if redirect_uris.is_empty() || !redirect_uris.iter().all(|u| valid_redirect_uri(u)) {
        return Err("client metadata has invalid redirect_uris".into());
    }
    let name = clean_name(doc["client_name"].as_str());
    if sowahabit::reserved_metadata(Some(client_id), &name, &redirect_uris)
        || doc["scope"].as_str().is_some_and(sowahabit::reserves_scope)
    {
        return Err("client metadata is reserved".into());
    }
    let client_uri = doc["client_uri"]
        .as_str()
        .filter(|u| valid_client_uri(u))
        .map(String::from);
    let uris_json = serde_json::to_string(&redirect_uris).unwrap_or_default();
    sqlx::query(&*crate::db::sql(
        "INSERT INTO oauth_clients (id, name, client_uri, redirect_uris) VALUES (?, ?, ?, ?) \
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, client_uri = excluded.client_uri, \
         redirect_uris = excluded.redirect_uris",
    ))
    .bind(client_id)
    .bind(&name)
    .bind(&client_uri)
    .bind(&uris_json)
    .execute(&st.db.pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(Client {
        id: client_id.to_string(),
        redirect_uris,
    })
}

/* ---------- authorization endpoint ---------- */

fn with_query(redirect_uri: &str, params: &[(&str, &str)]) -> String {
    match Url::parse(redirect_uri) {
        Ok(mut url) => {
            {
                let mut q = url.query_pairs_mut();
                for (k, v) in params {
                    q.append_pair(k, v);
                }
            }
            url.to_string()
        }
        Err(_) => redirect_uri.to_string(),
    }
}

fn error_page(message: &str) -> Response {
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\">\
             <title>Authorization error · TooDue</title>\
             <body style=\"font:16px/1.5 system-ui,sans-serif;max-width:32rem;margin:4rem auto;padding:0 1rem\">\
             <h1 style=\"font-size:1.25rem\">This connection request can't be completed</h1>\
             <p>{escaped}</p><p>Go back to the app you were connecting and try again.</p>"
        ),
    )
        .into_response()
}

pub async fn authorize(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let get = |k: &str| q.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let Some(client_id) = get("client_id") else {
        return error_page("The request is missing client_id.");
    };
    let scoped = client_id == sowahabit::CLIENT_ID;
    if scoped && st.sowahabit_secret.is_none() {
        return error_page("This app isn't registered with TooDue.");
    }
    if scoped && get("redirect_uri") != Some(sowahabit::REDIRECT_URI) {
        return error_page("The redirect URI doesn't match this app's registration.");
    }
    let client = if scoped {
        Client {
            id: sowahabit::CLIENT_ID.into(),
            redirect_uris: vec![sowahabit::REDIRECT_URI.into()],
        }
    } else {
        match load_client(&st, client_id).await {
            Ok(Some(c)) => c,
            Ok(None) => return error_page("This app isn't registered with TooDue."),
            Err(e) => return error_page(&e),
        }
    };
    let redirect_uri = if scoped {
        sowahabit::REDIRECT_URI
    } else {
        match get("redirect_uri") {
            Some(r) => r,
            None if client.redirect_uris.len() == 1 => client.redirect_uris[0].as_str(),
            None => return error_page("The request is missing redirect_uri."),
        }
    };
    if !client
        .redirect_uris
        .iter()
        .any(|r| redirect_matches(r, redirect_uri))
    {
        return error_page("The redirect URI doesn't match this app's registration.");
    }

    // From here on errors go back to the client.
    let state = get("state");
    let fail = |code: &str, desc: &str| {
        let mut params = vec![("error", code), ("error_description", desc)];
        if let Some(s) = state {
            params.push(("state", s));
        }
        Redirect::to(&with_query(redirect_uri, &params)).into_response()
    };
    if get("response_type") != Some("code") {
        return fail("unsupported_response_type", "response_type must be code");
    }
    let Some(challenge) = get("code_challenge") else {
        return fail("invalid_request", "PKCE code_challenge is required");
    };
    if get("code_challenge_method") != Some("S256") {
        return fail("invalid_request", "code_challenge_method must be S256");
    }
    let scope = if scoped {
        if !sowahabit::valid_challenge(challenge) {
            return fail("invalid_request", "invalid S256 code_challenge");
        }
        if q.get("resource")
            .is_some_and(|resource| resource != sowahabit::RESOURCE)
        {
            return fail("invalid_target", "unknown resource");
        }
        if get("scope") != Some(SOWAHABIT_SCOPE) {
            return fail("invalid_scope", "scope must be sowahabit_tasks");
        }
        SOWAHABIT_SCOPE.to_string()
    } else {
        if let Some(resource) = get("resource") {
            if resource.trim_end_matches('/') != mcp_url(&headers) {
                return fail("invalid_target", "unknown resource");
            }
        }
        let mut scopes = match get("scope") {
            Some(s) if sowahabit::reserves_scope(s) => {
                return fail("invalid_scope", "unsupported scope requested");
            }
            Some(s) => parse_scope(s),
            None => SCOPES.to_vec(),
        };
        if scopes.is_empty() {
            return fail("invalid_scope", "no supported scopes requested");
        }
        if !scopes.contains(&"read") {
            scopes.insert(0, "read");
        }
        scopes.join(" ")
    };

    let id = random_token();
    let res = sqlx::query(&*crate::db::sql(
        "INSERT INTO oauth_requests (id, client_id, redirect_uri, scope, state, code_challenge, resource, expires_at, redirect_explicit) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ))
    .bind(&id)
    .bind(&client.id)
    .bind(redirect_uri)
    .bind(scope)
    .bind(state)
    .bind(challenge)
    .bind(if scoped { Some(sowahabit::RESOURCE) } else { get("resource") })
    .bind(iso_in(Duration::seconds(REQUEST_SECS)))
    .bind(i64::from(get("redirect_uri").is_some()))
    .execute(&st.db.pool)
    .await;
    if let Err(e) = res {
        tracing::error!("database error: {e}");
        return fail("server_error", "internal error");
    }
    Redirect::to(&format!("/connect?request={id}")).into_response()
}

/* ---------- consent (called by the SPA with the session cookie) ---------- */

#[derive(sqlx::FromRow)]
struct PendingRequest {
    client_id: String,
    redirect_uri: String,
    scope: String,
    state: Option<String>,
    code_challenge: String,
    name: String,
    client_uri: Option<String>,
    redirect_explicit: i64,
}

async fn pending_request(st: &AppState, id: &str) -> ApiResult<PendingRequest> {
    sqlx::query_as::<_, PendingRequest>(&*crate::db::sql(
        "SELECT r.client_id, r.redirect_uri, r.scope, r.state, r.code_challenge, c.name, c.client_uri, r.redirect_explicit \
         FROM oauth_requests r JOIN oauth_clients c ON c.id = r.client_id \
         WHERE r.id = ? AND r.expires_at > ?",
    ))
    .bind(id)
    .bind(now_iso())
    .fetch_optional(&st.db.pool)
    .await?
    .filter(|req| {
        req.client_id != sowahabit::CLIENT_ID
            || (st.sowahabit_secret.is_some()
                && req.scope == SOWAHABIT_SCOPE
                && req.redirect_uri == sowahabit::REDIRECT_URI)
    })
    .ok_or_else(expired_request)
}

fn expired_request() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "This connection request has expired. Start again from the app you were connecting.".into(),
    )
}

fn consent_scopes(client_id: &str, scope: &str) -> Vec<&'static str> {
    if client_id == sowahabit::CLIENT_ID && scope == SOWAHABIT_SCOPE {
        vec![SOWAHABIT_SCOPE]
    } else {
        parse_scope(scope)
    }
}

/// Host (or scheme for app redirects) the user is sending the code to.
fn redirect_label(uri: &str) -> String {
    match Url::parse(uri) {
        Ok(u) => match u.host_str() {
            Some(h) if u.scheme() == "https" || u.scheme() == "http" => match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            },
            _ => format!("{}://", u.scheme()),
        },
        Err(_) => uri.to_string(),
    }
}

pub async fn request_info(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let req = pending_request(&st, &id).await?;
    let existing: Option<(String,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT scope FROM oauth_grants WHERE user_id = ? AND client_id = ?",
    ))
    .bind(user.id)
    .bind(&req.client_id)
    .fetch_optional(&st.db.pool)
    .await?;
    Ok(Json(json!({
        "client_name": req.name,
        "client_uri": req.client_uri,
        "redirect": redirect_label(&req.redirect_uri),
        "scopes": consent_scopes(&req.client_id, &req.scope),
        "connected_scopes": existing.map(|e| consent_scopes(&req.client_id, &e.0)),
    })))
}

#[derive(Deserialize)]
pub struct Decision {
    approve: bool,
    #[serde(default)]
    scopes: Vec<String>,
}

pub async fn decide(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<String>,
    Json(b): Json<Decision>,
) -> ApiResult<Json<Value>> {
    let req = pending_request(&st, &id).await?;
    let mut tx = st.db.pool.begin().await?;
    let consumed = sqlx::query(&*crate::db::sql(
        "DELETE FROM oauth_requests WHERE id = ? AND expires_at > ?",
    ))
    .bind(&id)
    .bind(now_iso())
    .execute(&mut *tx)
    .await?;
    if consumed.rows_affected() == 0 {
        return Err(expired_request());
    }
    let scoped = req.client_id == sowahabit::CLIENT_ID;
    let mut params: Vec<(&str, String)> = Vec::new();
    if b.approve && (!scoped || b.scopes == [SOWAHABIT_SCOPE]) {
        let scope = consent_scopes(&req.client_id, &req.scope)
            .into_iter()
            .filter(|s| *s == "read" || b.scopes.iter().any(|c| c == s))
            .collect::<Vec<_>>()
            .join(" ");
        let (grant_id,): (i64,) = sqlx::query_as(&*crate::db::sql(
            "INSERT INTO oauth_grants (user_id, client_id, scope) VALUES (?, ?, ?) \
             ON CONFLICT (user_id, client_id) DO UPDATE SET scope = excluded.scope RETURNING id",
        ))
        .bind(user.id)
        .bind(&req.client_id)
        .bind(&scope)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(&*crate::db::sql("UPDATE oauth_clients SET authorized = 1 WHERE id = ?"))
            .bind(&req.client_id)
            .execute(&mut *tx)
            .await?;
        // Sow a Habit has its own fixed scope outside read/write/delete; nothing to narrow there.
        if req.client_id != sowahabit::CLIENT_ID {
            narrow_grant_credentials(&mut tx, grant_id, &scope).await?;
        }
        let code = random_token();
        sqlx::query(&*crate::db::sql(
            "INSERT INTO oauth_codes (code_hash, grant_id, redirect_uri, code_challenge, scope, expires_at, redirect_explicit) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        ))
        .bind(hash_token(&code))
        .bind(grant_id)
        .bind(&req.redirect_uri)
        .bind(&req.code_challenge)
        .bind(&scope)
        .bind(iso_in(Duration::seconds(CODE_SECS)))
        .bind(req.redirect_explicit)
        .execute(&mut *tx)
        .await?;
        params.push(("code", code));
    } else {
        params.push(("error", "access_denied".into()));
        params.push(("error_description", "The user denied access".into()));
    }
    tx.commit().await?;
    if let Some(s) = req.state {
        params.push(("state", s));
    }
    let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let redirect_uri = if scoped {
        sowahabit::REDIRECT_URI
    } else {
        &req.redirect_uri
    };
    Ok(Json(json!({
        "redirect_to": with_query(redirect_uri, &pairs),
    })))
}

/* ---------- token endpoint ---------- */

#[derive(Serialize)]
struct TokenResponse {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    refresh_token: String,
    scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    revocation_token: Option<String>,
}

fn token_response(
    access: String,
    refresh: String,
    scope: &str,
    revocation_token: Option<String>,
) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        Json(TokenResponse {
            access_token: access,
            token_type: "Bearer",
            expires_in: ACCESS_TOKEN_SECS,
            refresh_token: refresh,
            scope: scope.to_string(),
            revocation_token,
        }),
    )
        .into_response()
}

async fn issue_tokens(
    tx: &mut Transaction<'_, Any>,
    grant_id: i64,
    scope: &str,
) -> Result<Response, OAuthError> {
    let access = format!("tdue_at_{}", random_token());
    let refresh = format!("tdue_rt_{}", random_token());
    for (token, kind, expires) in [
        (
            &access,
            "access",
            iso_in(Duration::seconds(ACCESS_TOKEN_SECS)),
        ),
        (
            &refresh,
            "refresh",
            iso_in(Duration::days(REFRESH_TOKEN_DAYS)),
        ),
    ] {
        sqlx::query(&*crate::db::sql(
            "INSERT INTO oauth_tokens (token_hash, grant_id, kind, scope, expires_at) VALUES (?, ?, ?, ?, ?)",
        ))
        .bind(hash_token(token))
        .bind(grant_id)
        .bind(kind)
        .bind(scope)
        .bind(expires)
        .execute(&mut **tx)
        .await?;
    }
    Ok(token_response(access, refresh, scope, None))
}

// Taking the parent lock first serializes token consumption with other exchanges
// and grant deletion. In SQLite the first write also avoids upgrading a read snapshot.
async fn lock_code_grant(
    tx: &mut Transaction<'_, Any>,
    code_hash: &str,
    scoped: bool,
) -> Result<Option<(i64, String, String)>, sqlx::Error> {
    let comparison = if scoped { "=" } else { "<>" };
    let statement = format!(
        "UPDATE oauth_grants SET scope = scope WHERE id = \
         (SELECT grant_id FROM oauth_codes WHERE code_hash = ?) \
         AND client_id {comparison} ? RETURNING id, client_id, scope",
    );
    sqlx::query_as(&*crate::db::sql(&statement))
        .bind(code_hash)
        .bind(sowahabit::CLIENT_ID)
        .fetch_optional(&mut **tx)
        .await
}

/// The scopes of `scope` that `allowed` still permits, in canonical order ("" if none).
pub fn clamp_scope(scope: &str, allowed: &str) -> String {
    let allowed = parse_scope(allowed);
    parse_scope(scope)
        .into_iter()
        .filter(|s| allowed.contains(s))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Consent changed: permanently cut existing tokens and unused codes down to the new scopes, and
/// drop any left with none, so a later re-widening can't revive what the user took away.
async fn narrow_grant_credentials(
    tx: &mut Transaction<'_, Any>,
    grant_id: i64,
    scope: &str,
) -> Result<(), sqlx::Error> {
    for (table, key) in [("oauth_tokens", "token_hash"), ("oauth_codes", "code_hash")] {
        let rows: Vec<(String, String)> = sqlx::query_as(&*crate::db::sql(&format!(
            "SELECT {key}, scope FROM {table} WHERE grant_id = ?"
        )))
        .bind(grant_id)
        .fetch_all(&mut **tx)
        .await?;
        for (hash, current) in rows {
            let narrowed = clamp_scope(&current, scope);
            if narrowed == current {
                continue;
            }
            if narrowed.is_empty() {
                sqlx::query(&*crate::db::sql(&format!("DELETE FROM {table} WHERE {key} = ?")))
                    .bind(hash)
                    .execute(&mut **tx)
                    .await?;
            } else {
                sqlx::query(&*crate::db::sql(&format!("UPDATE {table} SET scope = ? WHERE {key} = ?")))
                    .bind(narrowed)
                    .bind(hash)
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
    Ok(())
}

pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub async fn token(
    State(st): State<AppState>,
    Form(f): Form<HashMap<String, String>>,
) -> Result<Response, OAuthError> {
    let get = |k: &str| f.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let client_id = get("client_id")
        .ok_or_else(|| OAuthError::bad("invalid_request", "client_id is required"))?;
    if client_id == sowahabit::CLIENT_ID {
        return sowahabit::token(&st, &f).await;
    }

    let mut tx = st.db.pool.begin().await?;
    let response = match get("grant_type") {
        Some("authorization_code") => {
            let code = get("code")
                .ok_or_else(|| OAuthError::bad("invalid_request", "code is required"))?;
            let verifier = get("code_verifier")
                .ok_or_else(|| OAuthError::bad("invalid_request", "code_verifier is required"))?;
            let code_hash = hash_token(code);
            let invalid =
                || OAuthError::bad("invalid_grant", "authorization code is invalid or expired");
            let (grant_id, grant_client, grant_scope) = lock_code_grant(&mut tx, &code_hash, false)
                .await?
                .ok_or_else(invalid)?;
            let row: Option<(String, String, String, String, i64)> = sqlx::query_as(&*crate::db::sql(
                "DELETE FROM oauth_codes WHERE code_hash = ? AND grant_id = ? \
                 RETURNING redirect_uri, code_challenge, scope, expires_at, redirect_explicit",
            ))
            .bind(&code_hash)
            .bind(grant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (redirect_uri, challenge, scope, expires_at, explicit) = row.ok_or_else(invalid)?;
            let error = if expires_at <= now_iso() {
                Some(invalid())
            } else if grant_client != client_id {
                Some(OAuthError::bad(
                    "invalid_grant",
                    "code was issued to another client",
                ))
            } else if get("redirect_uri").is_some_and(|r| r != redirect_uri) {
                Some(OAuthError::bad("invalid_grant", "redirect_uri mismatch"))
            } else if get("redirect_uri").is_none() && explicit != 0 {
                // RFC 6749 §4.1.3: named at authorization, so it must be repeated here.
                Some(OAuthError::bad("invalid_grant", "redirect_uri is required"))
            } else if pkce_challenge(verifier) != challenge {
                Some(OAuthError::bad("invalid_grant", "PKCE verification failed"))
            } else {
                None
            };
            // Preserve single use even for an invalid exchange of a public-client code.
            if let Some(error) = error {
                tx.commit().await?;
                return Err(error);
            }
            // The user may have narrowed consent since this code was issued.
            let scope = clamp_scope(&scope, &grant_scope);
            if scope.is_empty() {
                tx.commit().await?;
                return Err(invalid());
            }
            issue_tokens(&mut tx, grant_id, &scope).await?
        }
        Some("refresh_token") => {
            let refresh = get("refresh_token")
                .ok_or_else(|| OAuthError::bad("invalid_request", "refresh_token is required"))?;
            let token_hash = hash_token(refresh);
            let invalid =
                || OAuthError::bad("invalid_grant", "refresh token is invalid or expired");
            let grant: Option<(i64, String)> = sqlx::query_as(&*crate::db::sql(
                "UPDATE oauth_grants SET scope = scope WHERE id = \
                 (SELECT grant_id FROM oauth_tokens WHERE token_hash = ? AND kind = 'refresh') \
                 AND client_id = ? RETURNING id, scope",
            ))
            .bind(&token_hash)
            .bind(client_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (grant_id, grant_scope) = grant.ok_or_else(invalid)?;
            let token_scope: String = sqlx::query_scalar(&*crate::db::sql(
                "DELETE FROM oauth_tokens WHERE token_hash = ? AND grant_id = ? \
                 AND kind = 'refresh' AND expires_at > ? RETURNING scope",
            ))
            .bind(&token_hash)
            .bind(grant_id)
            .bind(now_iso())
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
            // Clamp to the grant's current scopes in case the user narrowed permissions.
            let allowed_grant = parse_scope(&grant_scope);
            let current: Vec<&'static str> = parse_scope(&token_scope)
                .into_iter()
                .filter(|s| allowed_grant.contains(s))
                .collect();
            if current.is_empty() {
                return Err(invalid());
            }
            let scope = match get("scope") {
                Some(s) => {
                    let wanted = parse_scope(s);
                    if wanted.is_empty() || !wanted.iter().all(|w| current.contains(w)) {
                        return Err(OAuthError::bad("invalid_scope", "scope exceeds the grant"));
                    }
                    wanted.join(" ")
                }
                None => current.join(" "),
            };
            issue_tokens(&mut tx, grant_id, &scope).await?
        }
        _ => {
            return Err(OAuthError::bad(
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            ))
        }
    };
    tx.commit().await?;
    Ok(response)
}

pub async fn revoke(
    State(st): State<AppState>,
    Form(f): Form<HashMap<String, String>>,
) -> Result<StatusCode, OAuthError> {
    if f.get("client_id")
        .is_some_and(|id| id == sowahabit::CLIENT_ID)
        || f.get("token")
            .is_some_and(|token| sowahabit::is_credential(token))
    {
        return sowahabit::revoke(&st, &f).await;
    }
    if let Some(token) = f.get("token") {
        sqlx::query(&*crate::db::sql(
            "DELETE FROM oauth_tokens WHERE token_hash = ?",
        ))
        .bind(hash_token(token))
        .execute(&st.db.pool)
        .await?;
    }
    Ok(StatusCode::OK)
}

/* ---------- bearer resolution for /mcp ---------- */

pub struct OAuthAccess {
    pub user: User,
    pub scopes: Vec<&'static str>,
}

pub async fn access_from_token(st: &AppState, token: &str) -> ApiResult<Option<OAuthAccess>> {
    if token.starts_with(sowahabit::ACCESS_PREFIX) {
        return sowahabit::access_from_token(st, token).await;
    }
    let row: Option<(i64, String, String, i64, String, String)> = sqlx::query_as(&*crate::db::sql(
        "SELECT u.id, u.email, u.name, g.id, t.scope, g.scope FROM oauth_tokens t \
         JOIN oauth_grants g ON g.id = t.grant_id JOIN users u ON u.id = g.user_id \
         WHERE t.token_hash = ? AND t.kind = 'access' AND t.expires_at > ?",
    ))
    .bind(hash_token(token))
    .bind(now_iso())
    .fetch_optional(&st.db.pool)
    .await?;
    let Some((id, email, name, grant_id, token_scope, grant_scope)) = row else {
        return Ok(None);
    };
    let allowed_grant = parse_scope(&grant_scope);
    let scopes: Vec<&'static str> = parse_scope(&token_scope)
        .into_iter()
        .filter(|s| allowed_grant.contains(s))
        .collect();
    if scopes.is_empty() {
        return Ok(None);
    }
    mark_grant_used(st, grant_id).await?;
    Ok(Some(OAuthAccess {
        user: User { id, email, name },
        scopes,
    }))
}

async fn mark_grant_used(st: &AppState, grant_id: i64) -> ApiResult<()> {
    sqlx::query(&*crate::db::sql(
        "UPDATE oauth_grants SET last_used_at = ? WHERE id = ?",
    ))
    .bind(now_iso())
    .bind(grant_id)
    .execute(&st.db.pool)
    .await?;
    Ok(())
}

/* ---------- connected apps (settings screen) ---------- */

#[derive(Serialize, sqlx::FromRow)]
pub struct Connection {
    pub id: i64,
    pub client_name: String,
    pub client_uri: Option<String>,
    pub scope: String,
    pub last_used_at: Option<String>,
    pub created_at: String,
}

pub async fn list_connections(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<Vec<Connection>>> {
    let rows = sqlx::query_as::<_, Connection>(&*crate::db::sql(
        "SELECT g.id, c.name AS client_name, c.client_uri, g.scope, g.last_used_at, g.created_at \
         FROM oauth_grants g JOIN oauth_clients c ON c.id = g.client_id \
         WHERE g.user_id = ? ORDER BY g.created_at DESC",
    ))
    .bind(user.id)
    .fetch_all(&st.db.pool)
    .await?;
    Ok(Json(rows))
}

pub async fn remove_connection(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    // Tokens and codes cascade with the grant.
    let result = sqlx::query(&*crate::db::sql(
        "DELETE FROM oauth_grants WHERE id = ? AND user_id = ?",
    ))
    .bind(id)
    .bind(user.id)
    .execute(&st.db.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn server_info(headers: HeaderMap) -> Json<Value> {
    Json(json!({ "mcp_url": mcp_url(&headers) }))
}

/// Drops expired requests, codes, and tokens.
pub async fn cleanup(st: &AppState) {
    let now = now_iso();
    for table in [
        "oauth_requests",
        "oauth_codes",
        "oauth_tokens",
        "oauth_sowahabit_families",
        "oauth_sowahabit_tokens",
    ] {
        let sql = format!("DELETE FROM {table} WHERE expires_at <= ?");
        if let Err(e) = sqlx::query(&*crate::db::sql(&sql))
            .bind(&now)
            .execute(&st.db.pool)
            .await
        {
            tracing::warn!("oauth cleanup of {table} failed: {e}");
        }
    }
    // Clients registered dynamically (tdc_…) or from metadata documents (https://… client ids)
    // that were never approved and have no pending request are abandoned after a day. Clients
    // anyone approved (even if later disconnected) and the built-in rows are kept.
    let cutoff = iso_in(Duration::days(-1));
    if let Err(e) = sqlx::query(&*crate::db::sql(
        "DELETE FROM oauth_clients WHERE (substr(id, 1, 4) = 'tdc_' OR substr(id, 1, 8) = 'https://') AND authorized = 0 \
         AND created_at < ? \
         AND id NOT IN (SELECT client_id FROM oauth_grants) \
         AND id NOT IN (SELECT client_id FROM oauth_requests)",
    ))
    .bind(&cutoff)
    .execute(&st.db.pool)
    .await
    {
        tracing::warn!("oauth client cleanup failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_urls_trust_forwarded_headers_only_when_configured() {
        let mut h = HeaderMap::new();
        h.insert("host", "app.example.test".parse().unwrap());
        h.insert("x-forwarded-host", "evil.example".parse().unwrap());
        h.insert("x-forwarded-proto", "http".parse().unwrap());
        assert_eq!(base_url_from(&h, None, false), "https://app.example.test");
        assert_eq!(base_url_from(&h, None, true), "http://evil.example");
        assert_eq!(base_url_from(&h, Some("https://pub.example/"), true), "https://pub.example");
    }

    #[tokio::test]
    async fn cleanup_prunes_only_abandoned_registered_clients() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("schema.sql")).execute(&pool).await.unwrap();
        let old = "2000-01-01T00:00:00.000Z";
        sqlx::raw_sql(&format!(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (1, 'a@example.test', 'A', 'x', 'a');
             INSERT INTO oauth_clients (id, name, redirect_uris, created_at) VALUES
               ('tdc_abandoned', 'A', '[]', '{old}'),
               ('https://agent.example/meta.json', 'M', '[]', '{old}'),
               ('tdc_granted', 'G', '[]', '{old}'),
               ('tdc_disconnected', 'D', '[]', '{old}'),
               ('tdc_pending', 'P', '[]', '{old}'),
               ('tdc_recent', 'R', '[]', '2999-01-01T00:00:00.000Z');
             INSERT INTO oauth_grants (user_id, client_id, scope) VALUES (1, 'tdc_granted', 'read');
             UPDATE oauth_clients SET authorized = 1 WHERE id IN ('tdc_granted', 'tdc_disconnected');
             INSERT INTO oauth_requests (id, client_id, redirect_uri, code_challenge, scope, expires_at)
               VALUES ('r1', 'tdc_pending', 'https://x/cb', 'c', 'read', '2999-01-01T00:00:00.000Z');"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let st = AppState {
            db: crate::db::Database { pool: pool.clone(), kind: crate::db::DbKind::Sqlite },
            hub: crate::events::Hub::new(),
            data_dir: std::env::temp_dir(),
            http: reqwest::Client::new(),
            oauth_states: Default::default(),
            link_tokens: Default::default(),
            sowahabit_secret: None,
        };
        cleanup(&st).await;
        let ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM oauth_clients ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        let ids: Vec<&str> = ids.iter().map(|(id,)| id.as_str()).collect();
        // The built-in Sow a Habit row comes from the schema and must survive too.
        assert!(ids.contains(&"sowahabit"), "{ids:?}");
        for kept in ["tdc_granted", "tdc_disconnected", "tdc_pending", "tdc_recent"] {
            assert!(ids.contains(&kept), "{kept} missing from {ids:?}");
        }
        assert!(!ids.contains(&"tdc_abandoned") && !ids.contains(&"https://agent.example/meta.json"));
    }

    #[tokio::test]
    async fn narrowed_consent_stays_narrow_after_rewidening() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("schema.sql")).execute(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (1, 'a@example.test', 'A', 'x', 'a');
             INSERT INTO oauth_clients (id, name, redirect_uris) VALUES ('tdc_x', 'X', '[]');
             INSERT INTO oauth_grants (id, user_id, client_id, scope) VALUES (5, 1, 'tdc_x', 'read write delete');
             INSERT INTO oauth_tokens (token_hash, grant_id, kind, scope, expires_at) VALUES
               ('acc', 5, 'access', 'read write delete', '2999-01-01T00:00:00.000Z'),
               ('ref', 5, 'refresh', 'write', '2999-01-01T00:00:00.000Z');
             INSERT INTO oauth_codes (code_hash, grant_id, redirect_uri, code_challenge, scope, expires_at) VALUES
               ('code', 5, 'https://example.test/cb', 'c', 'read write', '2999-01-01T00:00:00.000Z');",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Narrow to read, then widen back to everything.
        for scope in ["read", "read write delete"] {
            let mut tx = pool.begin().await.unwrap();
            narrow_grant_credentials(&mut tx, 5, scope).await.unwrap();
            tx.commit().await.unwrap();
        }
        let tokens: Vec<(String, String)> =
            sqlx::query_as("SELECT token_hash, scope FROM oauth_tokens ORDER BY token_hash")
                .fetch_all(&pool)
                .await
                .unwrap();
        // The write-only refresh token had nothing left after narrowing, so it's gone.
        assert_eq!(tokens, vec![("acc".into(), "read".into())]);
        let codes: Vec<(String,)> = sqlx::query_as("SELECT scope FROM oauth_codes")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(codes, vec![("read".into(),)]);
        assert_eq!(clamp_scope("write read", "read delete"), "read");
    }

    #[test]
    fn pkce_matches_rfc7636_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn redirect_uri_rules() {
        assert!(valid_redirect_uri(
            "https://claude.ai/api/mcp/auth_callback"
        ));
        assert!(valid_redirect_uri("http://127.0.0.1:33418/callback"));
        assert!(valid_redirect_uri("http://localhost/callback"));
        assert!(valid_redirect_uri(
            "cursor://anysphere.cursor-mcp/oauth/callback"
        ));
        assert!(!valid_redirect_uri("http://evil.example/callback"));
        assert!(!valid_redirect_uri("javascript:alert(1)"));
        assert!(!valid_redirect_uri("https://example.com/cb#frag"));
        assert!(!valid_redirect_uri("not a url"));
    }

    #[test]
    fn loopback_redirects_ignore_port() {
        assert!(redirect_matches(
            "http://127.0.0.1:1234/callback",
            "http://127.0.0.1:5678/callback"
        ));
        assert!(!redirect_matches(
            "http://127.0.0.1:1234/callback",
            "http://127.0.0.1:5678/other"
        ));
        assert!(!redirect_matches(
            "https://example.com/cb",
            "https://example.com:8443/cb"
        ));
    }

    #[test]
    fn registration_response_omits_missing_client_uri() {
        let uris = vec!["https://a.example/cb".to_string()];
        let body = registration_response("tdc_x", "Agent", None, &uris);
        assert!(body.get("client_uri").is_none());
        assert!(body.as_object().unwrap().values().all(|v| !v.is_null()));
        let body = registration_response("tdc_x", "Agent", Some("https://a.example"), &uris);
        assert_eq!(body["client_uri"], "https://a.example");
    }

    #[test]
    fn scopes_are_normalized() {
        assert_eq!(parse_scope("delete read bogus"), vec!["read", "delete"]);
        assert!(parse_scope("").is_empty());
    }

    #[test]
    fn query_params_are_appended() {
        assert_eq!(
            with_query(
                "https://a.example/cb?x=1",
                &[("code", "abc"), ("state", "s t")]
            ),
            "https://a.example/cb?x=1&code=abc&state=s+t"
        );
    }

    #[test]
    fn client_uri_and_metadata_host_rules() {
        assert!(valid_client_uri("https://example.com"));
        assert!(valid_client_uri("https://example.com/app"));
        assert!(!valid_client_uri("https://"));
        assert!(!valid_client_uri("http://example.com"));
        assert!(!valid_client_uri("javascript:alert(1)"));

        assert!(is_disallowed_host("localhost"));
        assert!(is_disallowed_host("foo.localhost"));
        assert!(is_disallowed_host("127.0.0.1"));
        assert!(is_disallowed_host("169.254.169.254"));
        assert!(is_disallowed_host("10.0.0.1"));
        assert!(is_disallowed_host("192.168.1.4"));
        assert!(is_disallowed_host("[::1]"));
        assert!(is_disallowed_host("metadata.internal"));
        assert!(!is_disallowed_host("claude.ai"));
    }
}

#[cfg(test)]
mod sowahabit_tests;
