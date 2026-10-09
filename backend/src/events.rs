use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use futures::StreamExt;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use crate::auth::AuthUser;
use crate::db::{Database, DbKind};
use crate::AppState;

#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<OutEvent>,
    pg: Option<PgBridge>,
}

#[derive(Clone)]
pub struct OutEvent {
    pub recipients: Arc<Vec<i64>>,
    pub payload: Arc<String>,
}

#[derive(Clone)]
struct PgBridge {
    pool: sqlx::AnyPool,
    origin: Arc<String>,
}

#[derive(Deserialize, Serialize)]
struct PgEvent {
    origin: String,
    recipients: Vec<i64>,
    payload: String,
}

const PG_CHANNEL: &str = "toodue_events";
const PG_NOTIFY_MAX_PAYLOAD: usize = 7500;

impl Hub {
    pub fn new(db: &Database) -> Self {
        let (tx, _) = broadcast::channel(256);
        let pg = if db.kind == DbKind::Postgres {
            std::env::var("DATABASE_URL").ok().map(|url| {
                let mut bytes = [0u8; 16];
                rand::thread_rng().fill_bytes(&mut bytes);
                let origin = Arc::new(hex::encode(bytes));
                tokio::spawn(postgres_listener(url, origin.clone(), tx.clone()));
                PgBridge {
                    pool: db.pool.clone(),
                    origin,
                }
            })
        } else {
            None
        };
        Self { tx, pg }
    }

    pub fn publish(&self, recipients: Vec<i64>, kind: &str, data: serde_json::Value) {
        let payload = serde_json::json!({ "type": kind, "data": data }).to_string();
        let _ = self.tx.send(OutEvent {
            recipients: Arc::new(recipients.clone()),
            payload: Arc::new(payload.clone()),
        });
        if let Some(pg) = &self.pg {
            let event = build_pg_event(pg.origin.as_ref(), recipients, kind, &payload);
            let pool = pg.pool.clone();
            tokio::spawn(async move {
                if let Ok(message) = serde_json::to_string(&event) {
                    if let Err(err) =
                        sqlx::query(&*crate::db::sql("SELECT pg_notify('toodue_events', ?)"))
                            .bind(message)
                            .execute(&pool)
                            .await
                    {
                        tracing::warn!("failed to publish postgres realtime event: {err}");
                    }
                }
            });
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OutEvent> {
        self.tx.subscribe()
    }
}

fn build_pg_event(origin: &str, recipients: Vec<i64>, kind: &str, payload: &str) -> PgEvent {
    let mut event = PgEvent {
        origin: origin.to_string(),
        recipients,
        payload: payload.to_string(),
    };
    if serde_json::to_string(&event)
        .map(|message| message.len() > PG_NOTIFY_MAX_PAYLOAD)
        .unwrap_or(true)
    {
        let refresh = if kind.starts_with("project.") || kind == "projects.refresh" {
            "projects.refresh"
        } else {
            "tasks.refresh"
        };
        event.payload = serde_json::json!({ "type": refresh, "data": {} }).to_string();
    }
    event
}

async fn postgres_listener(
    database_url: String,
    origin: Arc<String>,
    tx: broadcast::Sender<OutEvent>,
) {
    let mut delay = Duration::from_secs(1);
    loop {
        match PgListener::connect(&database_url).await {
            Ok(mut listener) => {
                if let Err(err) = listener.listen(PG_CHANNEL).await {
                    tracing::warn!("failed to listen for postgres realtime events: {err}");
                } else {
                    tracing::info!("listening for postgres realtime events on {PG_CHANNEL}");
                    delay = Duration::from_secs(1);
                    loop {
                        match listener.recv().await {
                            Ok(notification) => {
                                match serde_json::from_str::<PgEvent>(notification.payload()) {
                                    Ok(ev) if ev.origin != *origin => {
                                        let _ = tx.send(OutEvent {
                                            recipients: Arc::new(ev.recipients),
                                            payload: Arc::new(ev.payload),
                                        });
                                    }
                                    Ok(_) => {}
                                    Err(err) => {
                                        tracing::warn!("invalid postgres realtime event: {err}")
                                    }
                                }
                            }
                            Err(err) => {
                                tracing::warn!("postgres realtime listener disconnected: {err}");
                                break;
                            }
                        }
                    }
                }
            }
            Err(err) => tracing::warn!("failed to connect postgres realtime listener: {err}"),
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

pub async fn sse_handler(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
) -> impl IntoResponse {
    let user_id = user.id;
    let stream = BroadcastStream::new(st.hub.subscribe()).filter_map(move |msg| {
        let out = match msg {
            Ok(ev) if ev.recipients.contains(&user_id) => Some(Ok::<Event, Infallible>(
                Event::default().data(ev.payload.as_str()),
            )),
            _ => None,
        };
        futures::future::ready(out)
    });
    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("ping"),
    );
    (
        [("cache-control", "no-cache"), ("x-accel-buffering", "no")],
        sse,
    )
}

pub async fn project_recipients(db: &sqlx::AnyPool, project_id: i64) -> Vec<i64> {
    sqlx::query_as::<_, (i64,)>(&*crate::db::sql(
        "SELECT user_id FROM project_members WHERE project_id = ?",
    ))
    .bind(project_id)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|r| r.0)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_event_keeps_small_payloads_inline() {
        let payload =
            serde_json::json!({ "type": "task.upsert", "data": { "id": 42 } }).to_string();
        let event = build_pg_event("origin", vec![1, 2], "task.upsert", &payload);
        assert_eq!(event.recipients, vec![1, 2]);
        assert_eq!(event.payload, payload);
    }

    #[test]
    fn postgres_event_falls_back_to_refresh_when_payload_is_too_large() {
        let payload = serde_json::json!({
            "type": "task.upsert",
            "data": { "id": 42, "description": "x".repeat(PG_NOTIFY_MAX_PAYLOAD) }
        })
        .to_string();
        let event = build_pg_event("origin", vec![1], "task.upsert", &payload);
        assert_eq!(
            event.payload,
            serde_json::json!({ "type": "tasks.refresh", "data": {} }).to_string()
        );
    }
}
