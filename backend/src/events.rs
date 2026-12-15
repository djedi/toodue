use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::Stream;
use futures::StreamExt;
use tokio::sync::broadcast;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;

/// What a lagging client is told so it reloads everything it may have missed.
const RESYNC: [&str; 2] = [
    r#"{"type":"projects.refresh","data":{}}"#,
    r#"{"type":"tasks.refresh","data":{}}"#,
];

use crate::auth::AuthUser;
use crate::AppState;

#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<OutEvent>,
}

#[derive(Clone)]
pub struct OutEvent {
    pub recipients: Arc<Vec<i64>>,
    pub payload: Arc<String>,
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx }
    }

    pub fn publish(&self, recipients: Vec<i64>, kind: &str, data: serde_json::Value) {
        let payload = serde_json::json!({ "type": kind, "data": data }).to_string();
        let _ = self.tx.send(OutEvent {
            recipients: Arc::new(recipients),
            payload: Arc::new(payload),
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OutEvent> {
        self.tx.subscribe()
    }
}

pub async fn sse_handler(
    State(st): State<AppState>,
    AuthUser(user): AuthUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let user_id = user.id;
    let stream = BroadcastStream::new(st.hub.subscribe()).flat_map(move |msg| {
        let out: Vec<Result<Event, Infallible>> = deliver(msg, user_id)
            .into_iter()
            .map(|payload| Ok(Event::default().data(payload)))
            .collect();
        futures::stream::iter(out)
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("ping"),
    )
}

/// The payloads one user's stream sends for a hub message.
fn deliver(msg: Result<OutEvent, BroadcastStreamRecvError>, user_id: i64) -> Vec<String> {
    match msg {
        Ok(ev) if ev.recipients.contains(&user_id) => vec![ev.payload.as_str().to_string()],
        Ok(_) => Vec::new(),
        // This client fell behind and missed events: have it reload instead of drifting.
        Err(BroadcastStreamRecvError::Lagged(_)) => RESYNC.iter().map(|p| p.to_string()).collect(),
    }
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
    fn lagging_clients_are_told_to_reload() {
        let ev = OutEvent { recipients: Arc::new(vec![1]), payload: Arc::new("{}".into()) };
        assert_eq!(deliver(Ok(ev.clone()), 1), vec!["{}".to_string()]);
        assert!(deliver(Ok(ev), 2).is_empty());
        let lag: Vec<serde_json::Value> = deliver(Err(BroadcastStreamRecvError::Lagged(5)), 1)
            .iter()
            .map(|p| serde_json::from_str(p).unwrap())
            .collect();
        // Exactly the event types shipped clients already handle.
        assert_eq!(
            lag,
            vec![
                serde_json::json!({ "type": "projects.refresh", "data": {} }),
                serde_json::json!({ "type": "tasks.refresh", "data": {} }),
            ]
        );
    }
}
