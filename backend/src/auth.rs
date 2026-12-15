use argon2::password_hash::rand_core::OsRng;
use crate::ratelimit::{self, ClientIp};
use argon2::password_hash::{PasswordHash, SaltString};
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use axum::extract::{FromRef, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderName, Method};
use axum::response::AppendHeaders;
use axum::Json;
use chrono::{Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::error::{ApiError, ApiResult};
use crate::models::User;
use crate::AppState;

const COOKIE_NAME: &str = "toodue_session";
const SESSION_DAYS: i64 = 60;

pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| {
            part.trim()
                .strip_prefix(concat!("toodue_session", "="))
                .map(str::to_string)
        })
}

#[derive(Clone)]
pub struct AuthUser(pub User);

#[derive(Clone)]
pub struct ApiUser(pub User);

/// A signed-in person (session cookie, native session token, or one-use link token), never an
/// API key. Required for account and security management: API keys, OAuth consent and
/// connections, calendar links, link tokens, account deletion.
#[derive(Clone)]
pub struct SessionUser(pub User);

pub(crate) async fn user_from_bearer(
    st: &AppState,
    headers: &HeaderMap,
) -> ApiResult<Option<User>> {
    let Some(token) = bearer_token(headers) else {
        return Ok(None);
    };
    let token_hash = hash_token(&token);
    let user = sqlx::query_as::<_, User>(&*crate::db::sql(
        "SELECT u.id, u.email, u.name FROM api_keys k \
         JOIN users u ON u.id = k.user_id WHERE k.token_hash = ?",
    ))
    .bind(&token_hash)
    .fetch_optional(&st.db.pool)
    .await?
    .ok_or_else(ApiError::unauthorized)?;
    sqlx::query(&*crate::db::sql(
        "UPDATE api_keys SET last_used_at = ? WHERE token_hash = ?",
    ))
    .bind(now_iso())
    .bind(&token_hash)
    .execute(&st.db.pool)
    .await?;
    Ok(Some(user))
}

/// Native (Capacitor) clients can't use the cookie cross-origin, so they send
/// their session token as a bearer header. EventSource can't set headers: current
/// builds open the SSE stream with a one-use `?link_token=`; `?access_token=` is
/// still accepted for builds released before that.
fn native_session_token(parts: &Parts) -> Option<String> {
    if let Some(token) = bearer_token(&parts.headers) {
        return Some(token);
    }
    if parts.method != Method::GET || !parts.uri.path().ends_with("/events") {
        return None;
    }
    query_param(parts, "access_token")
}

fn query_param(parts: &Parts, name: &str) -> Option<String> {
    parts.uri.query()?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name && !v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| v.to_string())
    })
}

/// Short-lived, single-use tokens that let a native client open one API URL
/// (an attachment download, the Google connect redirect) in the system
/// browser without handing it the session token. token -> (user, expiry, path).
pub type LinkTokens = Arc<Mutex<HashMap<String, (i64, i64, String)>>>;

const LINK_TOKEN_SECS: i64 = 60;

fn link_path_allowed(path: &str) -> bool {
    // "/events": the native app's live-update stream (EventSource can't send headers).
    path == "/events"
        || path == "/google/connect"
        || path
            .strip_prefix("/attachments/")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Deserialize)]
pub struct LinkTokenBody {
    pub path: String,
}

pub async fn link_token(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
    Json(b): Json<LinkTokenBody>,
) -> ApiResult<Json<serde_json::Value>> {
    if !link_path_allowed(&b.path) {
        return Err(ApiError::bad_request("unsupported link path"));
    }
    let token = random_token();
    let now = Utc::now().timestamp();
    let mut tokens = st.link_tokens.lock().unwrap();
    tokens.retain(|_, (_, exp, _)| *exp > now);
    tokens.insert(token.clone(), (user.id, now + LINK_TOKEN_SECS, b.path));
    Ok(Json(serde_json::json!({ "token": token })))
}

fn take_link_token(st: &AppState, parts: &Parts) -> Option<i64> {
    if parts.method != Method::GET {
        return None;
    }
    let token = query_param(parts, "link_token")?;
    let (user_id, exp, path) = st.link_tokens.lock().unwrap().remove(&token)?;
    // Nested routers see the path without the /api prefix.
    let req_path = parts.uri.path();
    let req_path = req_path.strip_prefix("/api").unwrap_or(req_path);
    (exp > Utc::now().timestamp() && req_path == path).then_some(user_id)
}

fn wants_native_session(headers: &HeaderMap) -> bool {
    headers
        .get("x-toodue-client")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "native")
}

async fn user_from_session(st: &AppState, token: &str) -> ApiResult<Option<User>> {
    let user = sqlx::query_as::<_, User>(&*crate::db::sql(
        "SELECT u.id, u.email, u.name FROM sessions s \
         JOIN users u ON u.id = s.user_id \
         WHERE s.token = ? AND s.expires_at > ?",
    ))
    .bind(token)
    .bind(now_iso())
    .fetch_optional(&st.db.pool)
    .await?;
    Ok(user)
}

async fn user_from_cookie(st: &AppState, headers: &HeaderMap) -> ApiResult<Option<User>> {
    let Some(token) = cookie_token(headers) else {
        return Ok(None);
    };
    let user = sqlx::query_as::<_, User>(&*crate::db::sql(
        "SELECT u.id, u.email, u.name FROM sessions s \
         JOIN users u ON u.id = s.user_id \
         WHERE s.token = ? AND s.expires_at > ?",
    ))
    .bind(&token)
    .bind(now_iso())
    .fetch_optional(&st.db.pool)
    .await?
    .ok_or_else(ApiError::unauthorized)?;
    Ok(Some(user))
}

/// Who is making the request. API keys only count when `allow_api_key` is set: they're for
/// scripts and agents working with tasks and projects, never for managing the account itself.
async fn authenticate(st: &AppState, parts: &Parts, allow_api_key: bool) -> ApiResult<Option<User>> {
    if let Some(token) = native_session_token(parts) {
        if let Some(user) = user_from_session(st, &token).await? {
            return Ok(Some(user));
        }
    }
    if let Some(user_id) = take_link_token(st, parts) {
        let user = sqlx::query_as::<_, User>(&*crate::db::sql(
            "SELECT id, email, name FROM users WHERE id = ?",
        ))
        .bind(user_id)
        .fetch_optional(&st.db.pool)
        .await?;
        if let Some(user) = user {
            return Ok(Some(user));
        }
    }
    if allow_api_key && bearer_token(&parts.headers).is_some() {
        if let Some(user) = user_from_bearer(st, &parts.headers).await? {
            return Ok(Some(user));
        }
    }
    user_from_cookie(st, &parts.headers).await
}

impl<S> FromRequestParts<S> for AuthUser
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let st = AppState::from_ref(state);
        authenticate(&st, parts, true)
            .await?
            .map(AuthUser)
            .ok_or_else(ApiError::unauthorized)
    }
}

impl<S> FromRequestParts<S> for SessionUser
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let st = AppState::from_ref(state);
        authenticate(&st, parts, false)
            .await?
            .map(SessionUser)
            .ok_or_else(ApiError::unauthorized)
    }
}

impl<S> FromRequestParts<S> for ApiUser
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let st = AppState::from_ref(state);
        let user = user_from_bearer(&st, &parts.headers)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(ApiUser(user))
    }
}

#[derive(Serialize)]
pub struct SessionBody {
    #[serde(flatten)]
    user: User,
    /// Only returned to native clients, which can't use the HttpOnly cookie.
    #[serde(skip_serializing_if = "Option::is_none")]
    session_token: Option<String>,
}

type SessionResponse = (AppendHeaders<[(HeaderName, String); 1]>, Json<SessionBody>);

fn is_https(headers: &HeaderMap) -> bool {
    is_https_from(
        headers,
        std::env::var("PUBLIC_URL").ok().as_deref(),
        crate::ratelimit::trust_proxy_headers(),
    )
}

/// Whether session cookies get `Secure`: from `PUBLIC_URL`, else a trusted proxy's
/// X-Forwarded-Proto.
fn is_https_from(headers: &HeaderMap, public_url: Option<&str>, trusted: bool) -> bool {
    if let Some(url) = public_url.filter(|s| !s.is_empty()) {
        return url.starts_with("https://");
    }
    trusted
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn session_cookie(token: &str, max_age: i64, secure: bool) -> String {
    let secure_attr = if secure { "; Secure" } else { "" };
    format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure_attr}")
}

// Argon2 is memory-hungry; cap how many hashes run at once so a burst of logins can't exhaust RAM.
static ARGON2_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// A hashing slot, or "busy" if none frees up soon: under a flood, requests are turned away
/// instead of queueing without bound behind it. Known and unknown emails wait the same way.
async fn argon2_slot() -> ApiResult<tokio::sync::SemaphorePermit<'static>> {
    // At most this many requests may wait for a slot; beyond it, answer busy right away.
    static WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    const MAX_WAITING: usize = 64;
    struct Waiting;
    impl Drop for Waiting {
        fn drop(&mut self) {
            WAITING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
    if WAITING.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= MAX_WAITING {
        WAITING.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        return Err(ApiError::busy());
    }
    let _waiting = Waiting;
    tokio::time::timeout(std::time::Duration::from_secs(5), ARGON2_SLOTS.acquire())
        .await
        .map_err(|_| ApiError::busy())?
        .map_err(|_| ApiError::internal("internal error"))
}

async fn hash_password(password: String) -> ApiResult<String> {
    let slot = argon2_slot().await?;
    tokio::task::spawn_blocking(move || {
        // Held until the hash finishes, even if the request is cancelled meanwhile.
        let _slot = slot;
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|_| ApiError::internal("could not hash password"))
    })
    .await
    .map_err(|_| ApiError::internal("could not hash password"))?
}

pub async fn warm_up_dummy_hash() -> ApiResult<()> {
    dummy_password_hash().await.map(|_| ())
}

/// A real Argon2 hash of a random password, computed once, for checking unknown emails against.
async fn dummy_password_hash() -> ApiResult<String> {
    static DUMMY: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    DUMMY
        .get_or_try_init(|| hash_password(random_token()))
        .await
        .cloned()
}

async fn verify_password(password: String, hash: String, invalid_msg: &'static str) -> ApiResult<()> {
    let slot = argon2_slot().await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let parsed =
            PasswordHash::new(&hash).map_err(|_| ApiError::internal("corrupt password hash"))?;
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .map_err(|_| ApiError::bad_request(invalid_msg))
    })
    .await
    .map_err(|_| ApiError::internal("internal error"))?
}

pub async fn cleanup_sessions(st: &AppState) {
    if let Err(e) = sqlx::query(&*crate::db::sql(
        "DELETE FROM sessions WHERE expires_at <= ?",
    ))
    .bind(now_iso())
    .execute(&st.db.pool)
    .await
    {
        tracing::warn!("session cleanup failed: {e}");
    }
}

/// Stores a new session for the user and returns its token.
async fn insert_session(conn: &mut sqlx::AnyConnection, user_id: i64) -> ApiResult<String> {
    let token = random_token();
    let expires = (Utc::now() + Duration::days(SESSION_DAYS))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    sqlx::query(&*crate::db::sql(
        "INSERT INTO sessions (token, user_id, expires_at) VALUES (?, ?, ?)",
    ))
    .bind(&token)
    .bind(user_id)
    .bind(&expires)
    .execute(conn)
    .await?;
    Ok(token)
}

async fn start_session(
    st: &AppState,
    user_id: i64,
    native: bool,
    secure: bool,
) -> ApiResult<SessionResponse> {
    let mut conn = st.db.pool.acquire().await?;
    let token = insert_session(&mut conn, user_id).await?;
    drop(conn);
    session_response(st, user_id, token, native, secure).await
}

fn session_body(user: User, token: String, native: bool, secure: bool) -> SessionResponse {
    let cookie = session_cookie(&token, SESSION_DAYS * 24 * 3600, secure);
    let session_token = native.then(|| token.clone());
    (AppendHeaders([(header::SET_COOKIE, cookie)]), Json(SessionBody { user, session_token }))
}

async fn session_response(
    st: &AppState,
    user_id: i64,
    token: String,
    native: bool,
    secure: bool,
) -> ApiResult<SessionResponse> {
    let user = sqlx::query_as::<_, User>(&*crate::db::sql(
        "SELECT id, email, name FROM users WHERE id = ?",
    ))
    .bind(user_id)
    .fetch_one(&st.db.pool)
    .await?;
    Ok(session_body(user, token, native, secure))
}

#[derive(Deserialize)]
pub struct RegisterBody {
    pub name: String,
    pub email: String,
    pub password: String,
}

pub async fn register(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(b): Json<RegisterBody>,
) -> ApiResult<SessionResponse> {
    ratelimit::check(&ratelimit::REGISTER_PER_IP, &ip)?;
    let email = b.email.trim().to_lowercase();
    let name = b.name.trim().to_string();
    if name.is_empty() || !email.contains('@') {
        return Err(ApiError::bad_request(
            "a name and a valid email are required",
        ));
    }
    if b.password.len() < 8 {
        return Err(ApiError::bad_request(
            "password must be at least 8 characters",
        ));
    }
    let existing: Option<(i64,)> =
        sqlx::query_as(&*crate::db::sql("SELECT id FROM users WHERE email = ?"))
            .bind(&email)
            .fetch_optional(&st.db.pool)
            .await?;
    if existing.is_some() {
        return Err(ApiError::bad_request(
            "an account with that email already exists",
        ));
    }

    let hash = hash_password(b.password).await?;

    let mut tx = st.db.pool.begin().await?;
    let inserted: Result<(i64,), sqlx::Error> = sqlx::query_as(&*crate::db::sql(
        "INSERT INTO users (email, name, password_hash, ics_token) VALUES (?, ?, ?, ?) RETURNING id",
    ))
    .bind(&email)
    .bind(&name)
    .bind(&hash)
    .bind(random_token())
    .fetch_one(&mut *tx)
    .await;
    let (user_id,) = match inserted {
        Ok(row) => row,
        Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() => {
            return Err(ApiError::bad_request(
                "an account with that email already exists",
            ));
        }
        Err(e) => return Err(e.into()),
    };

    let (project_id,): (i64,) = sqlx::query_as(&*crate::db::sql(
        "INSERT INTO projects (name, color, owner_id, is_inbox) VALUES ('Inbox', 'slate', ?, 1) RETURNING id",
    ))
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(&*crate::db::sql(
        "INSERT INTO project_members (project_id, user_id, role) VALUES (?, ?, 'owner')",
    ))
    .bind(project_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    // The session commits with the account, and nothing after the commit can fail: an error
    // must never leave an account the person can't sign up for again yet isn't signed into.
    let token = insert_session(&mut tx, user_id).await?;
    let user = sqlx::query_as::<_, User>(&*crate::db::sql(
        "SELECT id, email, name FROM users WHERE id = ?",
    ))
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(session_body(user, token, wants_native_session(&headers), is_https(&headers)))
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub email: String,
    pub password: String,
}

pub async fn login(
    State(st): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(b): Json<LoginBody>,
) -> ApiResult<SessionResponse> {
    let email = b.email.trim().to_lowercase();
    ratelimit::check(&ratelimit::LOGIN_PER_IP, &ip)?;
    ratelimit::check(&ratelimit::LOGIN_PER_EMAIL, &ratelimit::email_key(&email))?;
    let row: Option<(i64, String)> = sqlx::query_as(&*crate::db::sql(
        "SELECT id, password_hash FROM users WHERE email = ?",
    ))
    .bind(&email)
    .fetch_optional(&st.db.pool)
    .await?;
    let Some((user_id, hash)) = row else {
        // Spend the same Argon2 time as a real check, so response timing doesn't reveal which
        // emails have accounts.
        let dummy = dummy_password_hash().await?;
        // The mismatch is certain; any other outcome (busy, internal) is passed on exactly as a
        // real check would, so the response can't tell the two cases apart either.
        verify_password(b.password, dummy, "invalid email or password").await?;
        return Err(ApiError::bad_request("invalid email or password"));
    };
    verify_password(b.password, hash, "invalid email or password").await?;
    start_session(&st, user_id, wants_native_session(&headers), is_https(&headers)).await
}

pub async fn logout(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<AppendHeaders<[(HeaderName, String); 1]>> {
    for token in [cookie_token(&headers), bearer_token(&headers)]
        .into_iter()
        .flatten()
    {
        sqlx::query(&*crate::db::sql("DELETE FROM sessions WHERE token = ?"))
            .bind(&token)
            .execute(&st.db.pool)
            .await?;
    }
    let cookie = session_cookie("", 0, is_https(&headers));
    Ok(AppendHeaders([(header::SET_COOKIE, cookie)]))
}

pub async fn me(AuthUser(user): AuthUser) -> Json<User> {
    Json(user)
}

#[derive(Deserialize)]
pub struct DeleteAccountBody {
    pub password: String,
}

/// Permanently deletes the signed-in account (App Store guideline 5.1.1(v)).
/// The password is re-checked so a stolen session can't wipe an account.
pub async fn delete_account(
    State(st): State<AppState>,
    headers: HeaderMap,
    SessionUser(user): SessionUser,
    Json(b): Json<DeleteAccountBody>,
) -> ApiResult<AppendHeaders<[(HeaderName, String); 1]>> {
    let (hash,): (String,) = sqlx::query_as(&*crate::db::sql(
        "SELECT password_hash FROM users WHERE id = ?",
    ))
    .bind(user.id)
    .fetch_one(&st.db.pool)
    .await?;
    verify_password(b.password, hash, "incorrect password").await?;

    crate::gcal::teardown_for_user(&st, user.id).await;
    let DeletedAccount { files, detached_projects: detached, orphan_task_projects } =
        delete_user_data(&st.db.pool, st.db.kind, user.id).await?;
    crate::routes::projects::spawn_unlink_unreferenced(
        st.db.pool.clone(),
        st.data_dir.join("attachments"),
        files,
    );
    let mut orphan_members = Vec::new();
    for pid in &orphan_task_projects {
        orphan_members.extend(crate::events::project_recipients(&st.db.pool, *pid).await);
    }
    if !orphan_members.is_empty() {
        orphan_members.sort_unstable();
        orphan_members.dedup();
        st.hub.publish(orphan_members, "tasks.refresh", serde_json::json!({}));
    }
    if detached.len() > 32 {
        // Too many for individual events (the buffer could overflow): one refresh instead.
        let mut everyone = Vec::new();
        for pid in &detached {
            everyone.extend(crate::events::project_recipients(&st.db.pool, *pid).await);
        }
        everyone.sort_unstable();
        everyone.dedup();
        st.hub.publish(everyone.clone(), "projects.refresh", serde_json::json!({}));
        st.hub.publish(everyone, "tasks.refresh", serde_json::json!({}));
    } else {
        for pid in detached {
            let recipients = crate::events::project_recipients(&st.db.pool, pid).await;
            if let Ok(v) = crate::routes::projects::project_json(&st.db.pool, pid).await {
                st.hub.publish(recipients, "project.upsert", v);
            }
        }
    }
    crate::gcal::spawn_orphan_cleanup(&st);
    tracing::info!("deleted account {}", user.id);
    let cookie = session_cookie("", 0, is_https(&headers));
    Ok(AppendHeaders([(header::SET_COOKIE, cookie)]))
}

pub(crate) struct DeletedAccount {
    /// Attachment files to unlink (if nothing references them any more).
    pub files: Vec<String>,
    /// Other people's projects that were nested in the user's and moved to the top level.
    pub detached_projects: Vec<i64>,
    /// Projects holding subtasks whose parent task was deleted (they were detached).
    pub orphan_task_projects: Vec<i64>,
}

/// Removes a user and everything they own in one transaction. Tasks they
/// created in other people's projects stay with those projects, reassigned to
/// the project owner. Returns what to clean up and announce afterwards.
pub(crate) async fn delete_user_data(
    pool: &sqlx::AnyPool,
    kind: crate::db::DbKind,
    user_id: i64,
) -> Result<DeletedAccount, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Lock the user's projects first (SQLite: take the writer slot) so nobody can nest a
    // project under one of them between the detach below and the delete.
    if kind == crate::db::DbKind::Postgres {
        // The user row first: creating a project for this owner takes a key-share lock on it,
        // so no new project can appear (and be nested under) while we work.
        sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT id FROM projects WHERE owner_id = $1 FOR UPDATE")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("UPDATE users SET name = name WHERE id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
    }
    let files: Vec<(String,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT a.stored_name FROM attachments a JOIN tasks t ON t.id = a.task_id \
         JOIN projects p ON p.id = t.project_id \
         WHERE a.user_id = ? OR p.owner_id = ?",
    ))
    .bind(user_id)
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(&*crate::db::sql(
        "UPDATE tasks SET creator_id = (SELECT p.owner_id FROM projects p WHERE p.id = tasks.project_id) \
         WHERE creator_id = ? AND project_id IN (SELECT id FROM projects WHERE owner_id <> ?)",
    ))
    .bind(user_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    // Other people's projects nested under this user's projects move to the top level rather
    // than going down with them.
    let detached: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT id FROM projects WHERE owner_id <> ? \
         AND parent_id IN (SELECT id FROM projects WHERE owner_id = ?)",
    ))
    .bind(user_id)
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(&*crate::db::sql(
        "UPDATE projects SET parent_id = NULL WHERE owner_id <> ? \
         AND parent_id IN (SELECT id FROM projects WHERE owner_id = ?)",
    ))
    .bind(user_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    // Subtasks in surviving projects whose parent task is in one of the user's projects (older
    // data) are detached so the task cascade doesn't take them.
    let orphan_projects: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT DISTINCT project_id FROM tasks \
         WHERE project_id NOT IN (SELECT id FROM projects WHERE owner_id = ?) \
         AND parent_id IN (SELECT t.id FROM tasks t JOIN projects p ON p.id = t.project_id WHERE p.owner_id = ?)",
    ))
    .bind(user_id)
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(&*crate::db::sql(
        "UPDATE tasks SET parent_id = NULL \
         WHERE project_id NOT IN (SELECT id FROM projects WHERE owner_id = ?) \
         AND parent_id IN (SELECT t.id FROM tasks t JOIN projects p ON p.id = t.project_id WHERE p.owner_id = ?)",
    ))
    .bind(user_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&*crate::db::sql("DELETE FROM projects WHERE owner_id = ?"))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(&*crate::db::sql("DELETE FROM users WHERE id = ?"))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(DeletedAccount {
        files: files.into_iter().map(|r| r.0).collect(),
        detached_projects: detached.into_iter().map(|r| r.0).collect(),
        orphan_task_projects: orphan_projects.into_iter().map(|r| r.0).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::link_path_allowed;

    #[tokio::test]
    async fn api_keys_work_for_resources_but_not_account_management() {
        use super::{hash_token, AuthUser, SessionUser};
        use axum::extract::FromRequestParts;
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("schema.sql")).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (1, 'a@example.test', 'A', 'x', 'a')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO api_keys (user_id, name, prefix, token_hash) VALUES (1, 'script', 'tdue_test', ?)")
            .bind(hash_token("tdue_testkey"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sessions (token, user_id, expires_at) VALUES ('sess', 1, '2999-01-01T00:00:00.000Z')")
            .execute(&pool)
            .await
            .unwrap();
        let st = crate::AppState {
            db: crate::db::Database { pool, kind: crate::db::DbKind::Sqlite },
            hub: crate::events::Hub::new(),
            data_dir: std::env::temp_dir(),
            http: reqwest::Client::new(),
            oauth_states: Default::default(),
            link_tokens: Default::default(),
            sowahabit_secret: None,
        };
        let parts = |auth: &str| {
            let (parts, ()) = axum::http::Request::builder()
                .uri("/api-keys")
                .header("authorization", auth)
                .body(())
                .unwrap()
                .into_parts();
            parts
        };

        let key = "Bearer tdue_testkey";
        assert!(AuthUser::from_request_parts(&mut parts(key), &st).await.is_ok());
        assert!(SessionUser::from_request_parts(&mut parts(key), &st).await.is_err());
        // A native app's session token still counts as a signed-in person.
        assert!(SessionUser::from_request_parts(&mut parts("Bearer sess"), &st).await.is_ok());
    }

    #[tokio::test]
    async fn delete_user_data_removes_owned_data_and_keeps_shared_tasks() {
        use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
        sqlx::any::install_default_drivers();
        let path = std::env::temp_dir().join(format!(
            "toodue-delete-account-{}-{}.db",
            std::process::id(),
            super::random_token()
        ));
        let opts: AnyConnectOptions = format!("sqlite://{}?mode=rwc", path.display())
            .parse()
            .unwrap();
        let pool = AnyPoolOptions::new()
            .max_connections(1)
            .after_connect(|c, _| {
                Box::pin(async move {
                    sqlx::query("PRAGMA foreign_keys = ON").execute(c).await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("schema.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES \
               (1, 'gone@x.com', 'Gone', 'h', 't1'), (2, 'stay@x.com', 'Stay', 'h', 't2');
             INSERT INTO projects (id, name, owner_id) VALUES (10, 'Mine', 1), (20, 'Theirs', 2);
             INSERT INTO projects (id, name, owner_id, parent_id) VALUES (30, 'Theirs inside mine', 2, 10);
             INSERT INTO project_members (project_id, user_id) VALUES (10, 1), (20, 2), (20, 1), (30, 2), (10, 2);
             INSERT INTO tasks (id, project_id, creator_id, name) VALUES \
               (100, 10, 1, 'mine'), (200, 20, 1, 'mine in theirs'), (201, 20, 2, 'theirs');
             INSERT INTO tasks (id, project_id, creator_id, name, parent_id) VALUES (202, 20, 2, 'legacy subtask', 100);
             INSERT INTO attachments (task_id, user_id, filename, stored_name, mime, size) VALUES \
               (100, 1, 'a', 'own-file', 'text/plain', 1), (201, 2, 'b', 'their-file', 'text/plain', 1);
             INSERT INTO sessions (token, user_id, expires_at) VALUES ('s', 1, 'x');",
        )
        .execute(&pool)
        .await
        .unwrap();

        let deleted = super::delete_user_data(&pool, crate::db::DbKind::Sqlite, 1).await.unwrap();
        assert_eq!(deleted.files, ["own-file"]);
        assert_eq!(deleted.detached_projects, [30]);
        assert_eq!(deleted.orphan_task_projects, [20]);

        let count = |q: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(q)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(count("SELECT COUNT(*) FROM users WHERE id = 1").await, 0);
        assert_eq!(count("SELECT COUNT(*) FROM sessions").await, 0);
        assert_eq!(
            count("SELECT COUNT(*) FROM projects WHERE id = 10").await,
            0
        );
        assert_eq!(count("SELECT COUNT(*) FROM tasks WHERE id = 100").await, 0);
        assert_eq!(
            count("SELECT creator_id FROM tasks WHERE id = 200").await,
            2
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM project_members WHERE user_id = 1").await,
            0
        );
        assert_eq!(count("SELECT COUNT(*) FROM attachments").await, 1);
        assert_eq!(count("SELECT COUNT(*) FROM tasks WHERE id = 202 AND parent_id IS NULL").await, 1);
        // Their project that was nested in the deleted user's project survives, at the top.
        assert_eq!(count("SELECT COUNT(*) FROM projects WHERE id = 30 AND parent_id IS NULL").await, 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn secure_cookies_follow_public_url_or_a_trusted_proxy() {
        use super::is_https_from;
        let mut h = axum::http::HeaderMap::new();
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        assert!(!is_https_from(&h, None, false));
        assert!(is_https_from(&h, None, true));
        assert!(!is_https_from(&h, Some("http://localhost:8080"), true));
        assert!(is_https_from(&axum::http::HeaderMap::new(), Some("https://app.example"), false));
    }

    #[test]
    fn link_paths_are_restricted() {
        assert!(link_path_allowed("/google/connect"));
        assert!(link_path_allowed("/events"));
        assert!(link_path_allowed("/attachments/42"));
        assert!(!link_path_allowed("/attachments/"));
        assert!(!link_path_allowed("/attachments/42/../x"));
        assert!(!link_path_allowed("/tasks"));
    }
}
