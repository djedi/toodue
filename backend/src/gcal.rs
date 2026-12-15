//! Two-way Google Calendar sync.
//!
//! Outbound: dated, incomplete tasks are mirrored as events in a dedicated
//! "TooDue" calendar for every connected project member. Inbound: a watch
//! channel posts to /api/google/webhook when the user edits the calendar, and
//! date/time changes flow back onto the task (dates only — titles and other
//! fields stay owned by TooDue).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Redirect;
use axum::Json;
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::{now_iso, random_token, SessionUser};
use crate::error::{ApiError, ApiResult};
use crate::events::project_recipients;
use crate::models::Task;
use crate::routes::tasks::TASK_COLS;
use crate::AppState;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CAL_API: &str = "https://www.googleapis.com/calendar/v3";

/// Pending OAuth `state` params: state -> (user_id, expires_unix).
pub type OauthStates = Arc<Mutex<HashMap<String, (i64, i64)>>>;

type GRes<T> = Result<T, String>;

fn estr<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

struct Config {
    client_id: String,
    client_secret: String,
    public_url: String,
}

fn config() -> Option<Config> {
    Some(Config {
        client_id: std::env::var("GOOGLE_CLIENT_ID")
            .ok()
            .filter(|s| !s.is_empty())?,
        client_secret: std::env::var("GOOGLE_CLIENT_SECRET")
            .ok()
            .filter(|s| !s.is_empty())?,
        public_url: std::env::var("PUBLIC_URL")
            .ok()
            .filter(|s| !s.is_empty())?
            .trim_end_matches('/')
            .to_string(),
    })
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn iso_in(secs: i64) -> String {
    (Utc::now() + Duration::seconds(secs))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/* ---------- OAuth endpoints ---------- */

pub async fn status(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<Value>> {
    let row: Option<(String,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT calendar_id FROM google_accounts WHERE user_id = ?",
    ))
    .bind(user.id)
    .fetch_optional(&st.db.pool)
    .await?;
    Ok(Json(json!({
        "configured": config().is_some(),
        "connected": row.is_some(),
    })))
}

pub async fn connect(State(st): State<AppState>, SessionUser(user): SessionUser) -> ApiResult<Redirect> {
    let cfg = config().ok_or_else(|| {
        ApiError::bad_request("Google Calendar sync is not configured on this server")
    })?;
    let state_token = random_token();
    {
        let mut states = st.oauth_states.lock().unwrap();
        let now = Utc::now().timestamp();
        states.retain(|_, (_, exp)| *exp > now);
        states.insert(state_token.clone(), (user.id, now + 600));
    }
    let redirect_uri = format!("{}/api/google/callback", cfg.public_url);
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth\
         ?client_id={}&redirect_uri={}&response_type=code&scope={}\
         &access_type=offline&prompt={}&state={state_token}",
        urlencode(&cfg.client_id),
        urlencode(&redirect_uri),
        urlencode("https://www.googleapis.com/auth/calendar"),
        urlencode("select_account consent"),
    );
    Ok(Redirect::temporary(&url))
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
}

pub async fn callback(
    State(st): State<AppState>,
    Query(q): Query<CallbackQuery>,
) -> ApiResult<Redirect> {
    let cfg = config().ok_or_else(|| {
        ApiError::bad_request("Google Calendar sync is not configured on this server")
    })?;
    let (Some(code), Some(state_token)) = (q.code, q.state) else {
        // User cancelled at the consent screen.
        return Ok(Redirect::temporary("/"));
    };
    let user_id = {
        let mut states = st.oauth_states.lock().unwrap();
        match states.remove(&state_token) {
            Some((uid, exp)) if exp > Utc::now().timestamp() => uid,
            _ => {
                return Err(ApiError::bad_request(
                    "sign-in expired — go back to TooDue and connect again",
                ))
            }
        }
    };

    let redirect_uri = format!("{}/api/google/callback", cfg.public_url);
    let resp: Value = st
        .http
        .post(TOKEN_URL)
        .form(&[
            ("code", code.as_str()),
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| {
            tracing::error!("Google token exchange failed: {e}");
            ApiError::internal("Google token exchange failed")
        })?
        .json()
        .await
        .map_err(|e| {
            tracing::error!("Google token exchange parse failed: {e}");
            ApiError::internal("Google token exchange failed")
        })?;

    let access = resp["access_token"]
        .as_str()
        .ok_or_else(|| ApiError::bad_request("Google did not return an access token"))?
        .to_string();
    let refresh = resp["refresh_token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if refresh.is_empty() {
        return Err(ApiError::bad_request(
            "Google did not return a refresh token — remove TooDue at myaccount.google.com/permissions and connect again",
        ));
    }
    let expires_at = iso_in(resp["expires_in"].as_i64().unwrap_or(3600) - 60);

    // Reconnecting: clean up the previous calendar, channel, and stale event mappings first.
    // Remember the current setup (with a token from the account that owns it), but only tear it
    // down once the new calendar is in place: a failed reconnect leaves everything as it was.
    let old = current_setup(&st, user_id).await;

    let primary: Value = st
        .http
        .get(format!("{CAL_API}/calendars/primary"))
        .bearer_auth(&access)
        .send()
        .await
        .map_err(|e| {
            tracing::error!("Google Calendar unreachable: {e}");
            ApiError::internal("Google Calendar unreachable")
        })?
        .json()
        .await
        .map_err(|e| {
            tracing::error!("Google Calendar primary parse failed: {e}");
            ApiError::internal("Google Calendar unreachable")
        })?;
    let tz = primary["timeZone"].as_str().unwrap_or("UTC").to_string();

    let cal: Value = st
        .http
        .post(format!("{CAL_API}/calendars"))
        .bearer_auth(&access)
        .json(&json!({ "summary": "TooDue", "timeZone": tz }))
        .send()
        .await
        .map_err(|e| {
            tracing::error!("could not create Google calendar: {e}");
            ApiError::internal("could not create Google calendar")
        })?
        .json()
        .await
        .map_err(|e| {
            tracing::error!("could not parse created Google calendar: {e}");
            ApiError::internal("could not create Google calendar")
        })?;
    let calendar_id = cal["id"]
        .as_str()
        .ok_or_else(|| {
            tracing::error!("Google calendar creation returned no id: {cal}");
            ApiError::internal("could not create Google calendar")
        })?
        .to_string();

    // Switch to the new calendar and forget the old calendar's event mappings together, only
    // once the new calendar exists: a failed reconnect leaves the old setup intact.
    let mut tx = st.db.pool.begin().await?;
    sqlx::query(&*crate::db::sql("DELETE FROM gcal_events WHERE user_id = ?"))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(&*crate::db::sql(
        "INSERT INTO google_accounts (user_id, access_token, refresh_token, token_expires_at, calendar_id, time_zone) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(user_id) DO UPDATE SET \
           access_token = excluded.access_token, refresh_token = excluded.refresh_token, \
           token_expires_at = excluded.token_expires_at, calendar_id = excluded.calendar_id, \
           time_zone = excluded.time_zone, channel_id = NULL, resource_id = NULL, \
           channel_expires_at = NULL, sync_token = NULL",
    ))
    .bind(user_id)
    .bind(&access)
    .bind(&refresh)
    .bind(&expires_at)
    .bind(&calendar_id)
    .bind(&tz)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // Clean up the old calendar in the background, independent of this request and of the new
    // calendar's first sync below.
    if let Some(old) = old.filter(|old| old.calendar_id != calendar_id) {
        let st = st.clone();
        tokio::spawn(async move { remove_setup(&st, old).await });
    }

    let st2 = st.clone();
    tokio::spawn(async move {
        if let Err(e) = full_sync(&st2, user_id).await {
            tracing::warn!("gcal initial sync for user {user_id}: {e}");
        }
        if let Err(e) = start_watch(&st2, user_id).await {
            tracing::warn!("gcal watch for user {user_id}: {e}");
        }
        if let Err(e) = prime_sync_token(&st2, user_id).await {
            tracing::warn!("gcal sync token for user {user_id}: {e}");
        }
    });

    Ok(Redirect::temporary("/"))
}

/// Best-effort Google cleanup before an account is deleted.
pub(crate) async fn teardown_for_user(st: &AppState, user_id: i64) {
    let _ = teardown(st, user_id).await;
}

/// Best-effort removal of the user's channel and TooDue calendar at Google.
/// A user's current calendar setup, with a token that can still act on it.
struct OldSetup {
    token: String,
    calendar_id: String,
    channel: Option<(String, String)>,
}

async fn current_setup(st: &AppState, user_id: i64) -> Option<OldSetup> {
    let row: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(&*crate::db::sql(
        "SELECT calendar_id, channel_id, resource_id FROM google_accounts WHERE user_id = ?",
    ))
    .bind(user_id)
    .fetch_optional(&st.db.pool)
    .await
    .ok()
    .flatten();
    let (calendar_id, channel_id, resource_id) = row?;
    let (token, _, _) = access_token(st, user_id).await.ok()?;
    Some(OldSetup { token, calendar_id, channel: channel_id.zip(resource_id) })
}

/// Best effort: tell Google to stop sending notifications for a watch channel.
async fn stop_channel(st: &AppState, token: &str, channel_id: &str, resource_id: &str) {
    match st
        .http
        .post(format!("{CAL_API}/channels/stop"))
        .bearer_auth(token)
        .json(&json!({ "id": channel_id, "resourceId": resource_id }))
        .send()
        .await
    {
        Ok(res) if res.status().is_success() => {}
        // 404: already gone (expired), which is what we wanted.
        Ok(res) if res.status() == reqwest::StatusCode::NOT_FOUND => {}
        Ok(res) => tracing::warn!("gcal channel {channel_id} stop rejected: {}", res.status()),
        Err(e) => tracing::warn!("gcal channel {channel_id} stop failed: {e}"),
    }
}

/// Best effort: stop the setup's watch channel and delete its TooDue calendar.
async fn remove_setup(st: &AppState, old: OldSetup) {
    if let Some((cid, rid)) = &old.channel {
        stop_channel(st, &old.token, cid, rid).await;
    }
    let _ = st
        .http
        .delete(format!("{CAL_API}/calendars/{}", urlencode(&old.calendar_id)))
        .bearer_auth(&old.token)
        .send()
        .await;
}

async fn teardown(st: &AppState, user_id: i64) -> GRes<()> {
    if let Some(old) = current_setup(st, user_id).await {
        remove_setup(st, old).await;
    }
    Ok(())
}

pub async fn disconnect(
    State(st): State<AppState>,
    SessionUser(user): SessionUser,
) -> ApiResult<Json<Value>> {
    let _ = teardown(&st, user.id).await;
    sqlx::query(&*crate::db::sql(
        "DELETE FROM gcal_events WHERE user_id = ?",
    ))
    .bind(user.id)
    .execute(&st.db.pool)
    .await?;
    sqlx::query(&*crate::db::sql(
        "DELETE FROM google_accounts WHERE user_id = ?",
    ))
    .bind(user.id)
    .execute(&st.db.pool)
    .await?;
    Ok(Json(json!({ "ok": true })))
}

/* ---------- token handling ---------- */

/// Returns a valid (access_token, calendar_id, time_zone), refreshing if needed.
async fn access_token(st: &AppState, user_id: i64) -> GRes<(String, String, String)> {
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(&*crate::db::sql(
        "SELECT access_token, refresh_token, token_expires_at, calendar_id, time_zone \
         FROM google_accounts WHERE user_id = ?",
    ))
    .bind(user_id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?;
    let (access, refresh, expires, cal, tz) = row.ok_or("not connected")?;
    if expires > now_iso() {
        return Ok((access, cal, tz));
    }
    let cfg = config().ok_or("not configured")?;
    let resp: Value = st
        .http
        .post(TOKEN_URL)
        .form(&[
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("refresh_token", refresh.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .map_err(estr)?
        .json()
        .await
        .map_err(estr)?;
    let access = resp["access_token"]
        .as_str()
        .ok_or_else(|| format!("token refresh failed: {resp}"))?
        .to_string();
    let new_expires = iso_in(resp["expires_in"].as_i64().unwrap_or(3600) - 60);
    sqlx::query(&*crate::db::sql(
        "UPDATE google_accounts SET access_token = ?, token_expires_at = ? WHERE user_id = ?",
    ))
    .bind(&access)
    .bind(&new_expires)
    .bind(user_id)
    .execute(&st.db.pool)
    .await
    .map_err(estr)?;
    Ok((access, cal, tz))
}

/* ---------- outbound sync (tasks -> events) ---------- */

fn event_body(task: &Task, tz: &str) -> GRes<Value> {
    let date = task.due_date.as_deref().ok_or("task has no date")?;
    let (start, end) = if let Some(t) = &task.due_time {
        let start_dt = NaiveDateTime::parse_from_str(&format!("{date} {t}"), "%Y-%m-%d %H:%M")
            .map_err(estr)?;
        let end_dt = start_dt + Duration::hours(1);
        (
            json!({ "dateTime": start_dt.format("%Y-%m-%dT%H:%M:00").to_string(), "timeZone": tz }),
            json!({ "dateTime": end_dt.format("%Y-%m-%dT%H:%M:00").to_string(), "timeZone": tz }),
        )
    } else {
        let d = NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(estr)?;
        (
            json!({ "date": date }),
            json!({ "date": (d + Duration::days(1)).format("%Y-%m-%d").to_string() }),
        )
    };
    Ok(json!({
        "summary": task.name,
        "description": task.description,
        "start": start,
        "end": end,
        "extendedProperties": { "private": { "toodue_task_id": task.id.to_string() } },
    }))
}

async fn upsert_event(st: &AppState, user_id: i64, task: &Task) -> GRes<()> {
    let (token, cal, tz) = access_token(st, user_id).await?;
    let body = event_body(task, &tz)?;
    let existing: Option<(String,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT event_id FROM gcal_events WHERE user_id = ? AND task_id = ?",
    ))
    .bind(user_id)
    .bind(task.id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?;
    if let Some((event_id,)) = existing {
        let resp = st
            .http
            .patch(format!(
                "{CAL_API}/calendars/{}/events/{}",
                urlencode(&cal),
                urlencode(&event_id)
            ))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(estr)?;
        match resp.status().as_u16() {
            200..=299 => return Ok(()),
            404 | 410 => {} // event was deleted in Google; recreate it below
            s => return Err(format!("event update failed ({s})")),
        }
    }
    let resp = st
        .http
        .post(format!("{CAL_API}/calendars/{}/events", urlencode(&cal)))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .map_err(estr)?;
    if !resp.status().is_success() {
        return Err(format!("event insert failed ({})", resp.status()));
    }
    let v: Value = resp.json().await.map_err(estr)?;
    let event_id = v["id"].as_str().ok_or("event insert returned no id")?;
    sqlx::query(st.db.sql(
        "INSERT OR REPLACE INTO gcal_events (user_id, task_id, event_id) VALUES (?, ?, ?)",
        "INSERT INTO gcal_events (user_id, task_id, event_id) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, task_id) DO UPDATE SET event_id = EXCLUDED.event_id",
    ))
    .bind(user_id)
    .bind(task.id)
    .bind(event_id)
    .execute(&st.db.pool)
    .await
    .map_err(estr)?;
    Ok(())
}

async fn delete_event(st: &AppState, user_id: i64, task_id: i64) -> GRes<()> {
    let existing: Option<(String,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT event_id FROM gcal_events WHERE user_id = ? AND task_id = ?",
    ))
    .bind(user_id)
    .bind(task_id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?;
    if let Some((event_id,)) = existing {
        if let Ok((token, cal, _)) = access_token(st, user_id).await {
            let _ = st
                .http
                .delete(format!(
                    "{CAL_API}/calendars/{}/events/{}",
                    urlencode(&cal),
                    urlencode(&event_id)
                ))
                .bearer_auth(&token)
                .send()
                .await;
        }
        sqlx::query(&*crate::db::sql(
            "DELETE FROM gcal_events WHERE user_id = ? AND task_id = ?",
        ))
        .bind(user_id)
        .bind(task_id)
        .execute(&st.db.pool)
        .await
        .map_err(estr)?;
    }
    Ok(())
}

/// Reconciles one task with every connected member's calendar. Handles
/// deleted, completed, undated, and moved tasks by diffing desired state
/// against the mapping table.
async fn task_sync(st: &AppState, task_id: i64) -> GRes<()> {
    let sql = format!("SELECT {TASK_COLS} FROM tasks t WHERE t.id = ?");
    let task = sqlx::query_as::<_, Task>(&*crate::db::sql(&sql))
        .bind(task_id)
        .fetch_optional(&st.db.pool)
        .await
        .map_err(estr)?;

    let desired_users: Vec<i64> = match &task {
        Some(t) if t.due_date.is_some() && t.completed_at.is_none() => {
            sqlx::query_as::<_, (i64,)>(&*crate::db::sql(
                "SELECT ga.user_id FROM google_accounts ga \
                 JOIN project_members m ON m.user_id = ga.user_id WHERE m.project_id = ?",
            ))
            .bind(t.project_id)
            .fetch_all(&st.db.pool)
            .await
            .map_err(estr)?
            .into_iter()
            .map(|r| r.0)
            .collect()
        }
        _ => Vec::new(),
    };

    let mapped: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT user_id FROM gcal_events WHERE task_id = ?",
    ))
    .bind(task_id)
    .fetch_all(&st.db.pool)
    .await
    .map_err(estr)?;
    for (uid,) in &mapped {
        if !desired_users.contains(uid) {
            if let Err(e) = delete_event(st, *uid, task_id).await {
                tracing::warn!("gcal delete event (user {uid}, task {task_id}): {e}");
            }
        }
    }
    if let Some(t) = &task {
        for uid in &desired_users {
            if let Err(e) = upsert_event(st, *uid, t).await {
                tracing::warn!("gcal upsert event (user {uid}, task {task_id}): {e}");
            }
        }
    }
    Ok(())
}

pub fn spawn_task_sync(st: &AppState, task_id: i64) {
    if config().is_none() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = task_sync(&st, task_id).await {
            tracing::warn!("gcal sync task {task_id}: {e}");
        }
    });
}

/// Re-syncs every dated task in a project (share / member changes).
pub fn spawn_project_sync(st: &AppState, project_id: i64) {
    if config().is_none() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        let ids: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
            "SELECT id FROM tasks WHERE project_id = ? AND due_date IS NOT NULL",
        ))
        .bind(project_id)
        .fetch_all(&st.db.pool)
        .await
        .unwrap_or_default();
        for (id,) in ids {
            if let Err(e) = task_sync(&st, id).await {
                tracing::warn!("gcal sync task {id}: {e}");
            }
        }
    });
}

/// Cleans up events whose tasks no longer exist (bulk deletes, project deletes).
pub fn spawn_orphan_cleanup(st: &AppState) {
    if config().is_none() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        let ids: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
            "SELECT DISTINCT task_id FROM gcal_events WHERE task_id NOT IN (SELECT id FROM tasks)",
        ))
        .fetch_all(&st.db.pool)
        .await
        .unwrap_or_default();
        for (id,) in ids {
            if let Err(e) = task_sync(&st, id).await {
                tracing::warn!("gcal cleanup task {id}: {e}");
            }
        }
    });
}

pub fn spawn_full_sync(st: &AppState, user_id: i64) {
    if config().is_none() {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = full_sync(&st, user_id).await {
            tracing::warn!("gcal full sync for user {user_id}: {e}");
        }
    });
}

async fn full_sync(st: &AppState, user_id: i64) -> GRes<()> {
    let sql = format!(
        "SELECT {TASK_COLS} FROM tasks t WHERE t.completed_at IS NULL AND t.due_date IS NOT NULL \
         AND t.project_id IN (SELECT project_id FROM project_members WHERE user_id = ?)"
    );
    let tasks = sqlx::query_as::<_, Task>(&*crate::db::sql(&sql))
        .bind(user_id)
        .fetch_all(&st.db.pool)
        .await
        .map_err(estr)?;
    let desired: HashSet<i64> = tasks.iter().map(|t| t.id).collect();

    let mapped: Vec<(i64,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT task_id FROM gcal_events WHERE user_id = ?",
    ))
    .bind(user_id)
    .fetch_all(&st.db.pool)
    .await
    .map_err(estr)?;
    for (tid,) in mapped {
        if !desired.contains(&tid) {
            let _ = delete_event(st, user_id, tid).await;
        }
    }
    for t in &tasks {
        if let Err(e) = upsert_event(st, user_id, t).await {
            tracing::warn!("gcal upsert (user {user_id}, task {}): {e}", t.id);
        }
    }
    Ok(())
}

/* ---------- inbound sync (events -> tasks) ---------- */

async fn start_watch(st: &AppState, user_id: i64) -> GRes<()> {
    let cfg = config().ok_or("not configured")?;
    if !cfg.public_url.starts_with("https://") {
        // Google requires an HTTPS webhook; outbound-only sync in local dev.
        return Ok(());
    }
    let (token, cal, _) = access_token(st, user_id).await?;
    let previous: Option<(Option<String>, Option<String>)> = sqlx::query_as(&*crate::db::sql(
        "SELECT channel_id, resource_id FROM google_accounts WHERE user_id = ? AND calendar_id = ?",
    ))
    .bind(user_id)
    .bind(&cal)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?;
    let Some((old_channel, old_resource)) = previous else {
        return Ok(()); // the calendar changed (reconnected) before we started
    };
    let channel_id = random_token();
    let resp: Value = st
        .http
        .post(format!(
            "{CAL_API}/calendars/{}/events/watch",
            urlencode(&cal)
        ))
        .bearer_auth(&token)
        .json(&json!({
            "id": channel_id,
            "type": "web_hook",
            "address": format!("{}/api/google/webhook", cfg.public_url),
        }))
        .send()
        .await
        .map_err(estr)?
        .json()
        .await
        .map_err(estr)?;
    let resource_id = resp["resourceId"]
        .as_str()
        .ok_or_else(|| format!("watch failed: {resp}"))?;
    let expires = resp["expiration"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| resp["expiration"].as_i64())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    // Only if nothing changed meanwhile (a reconnect to another calendar, or another renewal):
    // otherwise this new channel would be recorded against the wrong setup.
    let updated = sqlx::query(&*crate::db::sql(
        "UPDATE google_accounts SET channel_id = ?, resource_id = ?, channel_expires_at = ? \
         WHERE user_id = ? AND calendar_id = ? \
         AND (channel_id = ? OR (channel_id IS NULL AND ? IS NULL))",
    ))
    .bind(&channel_id)
    .bind(resource_id)
    .bind(&expires)
    .bind(user_id)
    .bind(&cal)
    .bind(&old_channel)
    .bind(&old_channel)
    .execute(&st.db.pool)
    .await;
    let updated = match updated {
        Ok(updated) => updated,
        Err(e) => {
            // Couldn't record it, so nothing would ever stop it: stop it now.
            stop_channel(st, &token, &channel_id, resource_id).await;
            return Err(estr(e));
        }
    };
    if updated.rows_affected() == 0 {
        // Lost the race: this channel isn't recorded anywhere, so stop it right away.
        stop_channel(st, &token, &channel_id, resource_id).await;
        return Ok(());
    }
    // The new channel is live: stop the one it replaces so Google stops calling for it.
    if let (Some(old_channel), Some(old_resource)) = (old_channel, old_resource) {
        stop_channel(st, &token, &old_channel, &old_resource).await;
    }
    Ok(())
}

/// Pages through the event list solely to obtain a fresh nextSyncToken.
async fn prime_sync_token(st: &AppState, user_id: i64) -> GRes<()> {
    let (token, cal, _) = access_token(st, user_id).await?;
    let mut page_token: Option<String> = None;
    loop {
        let mut url = format!(
            "{CAL_API}/calendars/{}/events?maxResults=250&showDeleted=true",
            urlencode(&cal)
        );
        if let Some(p) = &page_token {
            url += &format!("&pageToken={}", urlencode(p));
        }
        let v: Value = st
            .http
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(estr)?
            .json()
            .await
            .map_err(estr)?;
        if let Some(next) = v["nextPageToken"].as_str() {
            page_token = Some(next.to_string());
            continue;
        }
        let sync = v["nextSyncToken"].as_str().ok_or("no sync token")?;
        sqlx::query(&*crate::db::sql(
            "UPDATE google_accounts SET sync_token = ? WHERE user_id = ?",
        ))
        .bind(sync)
        .bind(user_id)
        .execute(&st.db.pool)
        .await
        .map_err(estr)?;
        return Ok(());
    }
}

pub async fn webhook(State(st): State<AppState>, headers: HeaderMap) -> StatusCode {
    let channel = headers
        .get("x-goog-channel-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let resource_state = headers
        .get("x-goog-resource-state")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let resource_id = headers
        .get("x-goog-resource-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    // Only real change notifications ("exists"/"not_exists") trigger a sync.
    if channel.is_empty() || !matches!(resource_state.as_str(), "exists" | "not_exists") {
        return StatusCode::OK;
    }
    let row: Option<(i64, Option<String>)> = sqlx::query_as(&*crate::db::sql(
        "SELECT user_id, resource_id FROM google_accounts WHERE channel_id = ?",
    ))
    .bind(&channel)
    .fetch_optional(&st.db.pool)
    .await
    .ok()
    .flatten();
    if let Some((user_id, expected_resource)) = row {
        if expected_resource.as_deref().is_none_or(|e| e.is_empty() || e != resource_id) {
            return StatusCode::OK;
        }
        let st = st.clone();
        tokio::spawn(async move {
            if let Err(e) = incremental_sync(&st, user_id).await {
                tracing::warn!("gcal incremental sync for user {user_id}: {e}");
            }
        });
    }
    StatusCode::OK
}

async fn incremental_sync(st: &AppState, user_id: i64) -> GRes<()> {
    let (token, cal, _) = access_token(st, user_id).await?;
    let (sync_token,): (Option<String>,) = sqlx::query_as(&*crate::db::sql(
        "SELECT sync_token FROM google_accounts WHERE user_id = ?",
    ))
    .bind(user_id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?
    .ok_or("not connected")?;
    let Some(sync) = sync_token else {
        return prime_sync_token(st, user_id).await;
    };

    let mut page_token: Option<String> = None;
    loop {
        let mut url = format!(
            "{CAL_API}/calendars/{}/events?maxResults=250",
            urlencode(&cal)
        );
        if let Some(p) = &page_token {
            url += &format!("&pageToken={}", urlencode(p));
        } else {
            url += &format!("&syncToken={}", urlencode(&sync));
        }
        let resp = st
            .http
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(estr)?;
        if resp.status().as_u16() == 410 {
            // Sync token expired; re-prime and catch changes on the next ping.
            sqlx::query(&*crate::db::sql(
                "UPDATE google_accounts SET sync_token = NULL WHERE user_id = ?",
            ))
            .bind(user_id)
            .execute(&st.db.pool)
            .await
            .map_err(estr)?;
            return prime_sync_token(st, user_id).await;
        }
        let v: Value = resp.json().await.map_err(estr)?;
        let empty = Vec::new();
        for item in v["items"].as_array().unwrap_or(&empty) {
            if let Err(e) = apply_event(st, user_id, item).await {
                tracing::warn!("gcal apply event for user {user_id}: {e}");
            }
        }
        if let Some(next) = v["nextPageToken"].as_str() {
            page_token = Some(next.to_string());
            continue;
        }
        if let Some(ns) = v["nextSyncToken"].as_str() {
            sqlx::query(&*crate::db::sql(
                "UPDATE google_accounts SET sync_token = ? WHERE user_id = ?",
            ))
            .bind(ns)
            .bind(user_id)
            .execute(&st.db.pool)
            .await
            .map_err(estr)?;
        }
        return Ok(());
    }
}

/// Applies a changed Google event back onto its task (date/time only).
async fn apply_event(st: &AppState, user_id: i64, ev: &Value) -> GRes<()> {
    if ev["status"].as_str() == Some("cancelled") {
        return Ok(());
    }
    let Some(task_id) = ev["extendedProperties"]["private"]["toodue_task_id"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return Ok(()); // not one of ours
    };
    let sql = format!("SELECT {TASK_COLS} FROM tasks t WHERE t.id = ?");
    let Some(task) = sqlx::query_as::<_, Task>(&*crate::db::sql(&sql))
        .bind(task_id)
        .fetch_optional(&st.db.pool)
        .await
        .map_err(estr)?
    else {
        return Ok(());
    };
    let member: Option<(i64,)> = sqlx::query_as(&*crate::db::sql(
        "SELECT 1 FROM project_members WHERE project_id = ? AND user_id = ?",
    ))
    .bind(task.project_id)
    .bind(user_id)
    .fetch_optional(&st.db.pool)
    .await
    .map_err(estr)?;
    if member.is_none() {
        return Ok(());
    }

    let (new_date, new_time) = if let Some(d) = ev["start"]["date"].as_str() {
        let Ok(date) = NaiveDate::parse_from_str(d, "%Y-%m-%d") else {
            return Ok(());
        };
        (Some(date.format("%Y-%m-%d").to_string()), None)
    } else if let Some(dt) = ev["start"]["dateTime"].as_str() {
        let Some((date, time)) = parse_event_datetime(dt) else {
            return Ok(());
        };
        (Some(date), Some(time))
    } else {
        return Ok(());
    };

    if task.due_date == new_date && task.due_time == new_time {
        return Ok(());
    }

    let now = now_iso();
    sqlx::query(&*crate::db::sql(
        "UPDATE tasks SET due_date = ?, due_time = ?, repeat_anchor = CASE WHEN repeat_rule IS NOT NULL THEN ? ELSE repeat_anchor END, updated_at = ? WHERE id = ?",
    ))
    .bind(&new_date)
    .bind(&new_time)
    .bind(&new_date)
    .bind(&now)
    .bind(task_id)
    .execute(&st.db.pool)
    .await
    .map_err(estr)?;

    let fresh = sqlx::query_as::<_, Task>(&*crate::db::sql(&sql))
        .bind(task_id)
        .fetch_one(&st.db.pool)
        .await
        .map_err(estr)?;
    let recipients = project_recipients(&st.db.pool, fresh.project_id).await;
    st.hub.publish(
        recipients,
        "task.upsert",
        serde_json::to_value(&fresh).map_err(estr)?,
    );
    // Propagate to the other members' calendars too (no-op for the editor).
    task_sync(st, task_id).await?;
    Ok(())
}

/* ---------- channel renewal ---------- */

/// Runs periodically: renews watch channels expiring within a day and primes
/// missing sync tokens.
pub async fn renew_channels(st: &AppState) {
    if config().is_none() {
        return;
    }
    let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(&*crate::db::sql(
        "SELECT user_id, channel_expires_at, sync_token FROM google_accounts",
    ))
    .fetch_all(&st.db.pool)
    .await
    .unwrap_or_default();
    for (user_id, expires, sync_token) in rows {
        let needs_renewal = expires.map(|e| e < iso_in(24 * 3600)).unwrap_or(true);
        if needs_renewal {
            if let Err(e) = start_watch(st, user_id).await {
                tracing::warn!("gcal channel renewal for user {user_id}: {e}");
            }
        }
        if sync_token.is_none() {
            if let Err(e) = prime_sync_token(st, user_id).await {
                tracing::warn!("gcal sync token for user {user_id}: {e}");
            }
        }
    }
}

/// Google sends RFC 3339 timestamps. Keep the wall-clock date and time in the event's own offset:
/// events live in the user's own timezone. Anything that doesn't parse whole is rejected.
fn parse_event_datetime(dt: &str) -> Option<(String, String)> {
    // Events created with a separate `timeZone` may carry a bare local timestamp instead.
    let local = match DateTime::parse_from_rfc3339(dt) {
        Ok(t) => t.naive_local(),
        Err(_) => NaiveDateTime::parse_from_str(dt, "%Y-%m-%dT%H:%M:%S%.f").ok()?,
    };
    Some((local.format("%Y-%m-%d").to_string(), local.format("%H:%M").to_string()))
}

#[cfg(test)]
mod event_datetime_tests {
    use super::parse_event_datetime;

    #[test]
    fn keeps_wall_clock_and_rejects_garbage() {
        assert_eq!(
            parse_event_datetime("2026-12-14T09:30:00-07:00"),
            Some(("2026-12-14".into(), "09:30".into()))
        );
        assert_eq!(parse_event_datetime("2026-12-14X09:30garbage"), None);
        assert_eq!(
            parse_event_datetime("2026-12-14T09:30:00"),
            Some(("2026-12-14".into(), "09:30".into()))
        );
        assert_eq!(parse_event_datetime("2026-12-14T09:30"), None);
    }
}
