mod auth;
mod db;
mod error;
mod events;
mod gcal;
mod ics;
mod mcp;
mod models;
mod oauth;
mod ratelimit;
mod routes;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::DefaultBodyLimit;
use axum::http::{header, HeaderName, HeaderValue};
use axum::routing::{delete, get, post};
use axum::Router;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

#[derive(Clone)]
pub struct AppState {
    pub db: db::Database,
    pub hub: events::Hub,
    pub data_dir: PathBuf,
    pub http: reqwest::Client,
    pub oauth_states: gcal::OauthStates,
    pub link_tokens: auth::LinkTokens,
    pub sowahabit_secret: Option<oauth::SowahabitSecret>,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "toodue=info,tower_http=info".into()),
        )
        .init();

    let data_dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "./data".into()));
    std::fs::create_dir_all(data_dir.join("attachments")).expect("create data dir");

    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("build http client");

    let db = db::connect(&data_dir).await.expect("open database");
    let state = AppState {
        db,
        hub: events::Hub::new(),
        data_dir,
        http,
        oauth_states: Arc::new(Mutex::new(std::collections::HashMap::new())),
        link_tokens: Arc::new(Mutex::new(std::collections::HashMap::new())),
        sowahabit_secret: oauth::SowahabitSecret::from_env(),
    };

    // Keep Google Calendar watch channels alive and sync tokens primed.
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
            loop {
                interval.tick().await;
                gcal::renew_channels(&st).await;
            }
        });
    }

    // Expire stale sessions and OAuth requests, codes, and tokens.
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                interval.tick().await;
                auth::cleanup_sessions(&st).await;
                oauth::cleanup(&st).await;
            }
        });
    }

    if std::env::var("PUBLIC_URL").map_or(true, |v| v.is_empty()) {
        tracing::warn!(
            "PUBLIC_URL is not set: OAuth discovery URLs come from each request's Host (X-Forwarded-* only with TRUST_PROXY_HEADERS=1) and Google Calendar sync is off; set it in production"
        );
    }
    // Compute the dummy hash for unknown-email logins before serving, so no login waits on it.
    auth::warm_up_dummy_hash().await.expect("could not prepare password hashing");

    let app = router(state);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("TooDue listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    // Peer addresses feed rate limiting when no reverse proxy sets X-Forwarded-For.
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .expect("server");
}

/// Every route the server answers, with shared layers.
fn router(state: AppState) -> Router {
    let mobile_content =
        PathBuf::from(std::env::var("STATIC_DIR").unwrap_or_else(|_| "./static".into()))
            .join("mobile/content.json");
    let api = Router::new()
        .route_service("/mobile/content.json", ServeFile::new(mobile_content))
        .route("/auth/register", post(auth::register))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me).delete(auth::delete_account))
        .route("/auth/link-token", post(auth::link_token))
        .route("/me", get(auth::me))
        .route(
            "/api-keys",
            get(routes::api_keys::list).post(routes::api_keys::create),
        )
        .route("/api-keys/{id}", delete(routes::api_keys::remove))
        .route("/mcp/info", get(oauth::server_info))
        .route("/oauth/connections", get(oauth::list_connections))
        .route("/oauth/connections/{id}", delete(oauth::remove_connection))
        .route(
            "/oauth/requests/{id}",
            get(oauth::request_info).post(oauth::decide),
        )
        .route("/ai/me", get(routes::ai::me))
        .route(
            "/ai/projects",
            get(routes::ai::list_projects).post(routes::ai::create_project),
        )
        .route("/ai/projects/{id}", get(routes::ai::project_detail))
        .route(
            "/ai/tasks",
            get(routes::ai::list_tasks).post(routes::ai::create_task),
        )
        .route("/ai/tasks/search", get(routes::ai::search_tasks))
        .route(
            "/ai/tasks/{id}",
            get(routes::ai::task_detail)
                .patch(routes::ai::update_task)
                .delete(routes::ai::delete_task),
        )
        .route(
            "/projects",
            get(routes::projects::list).post(routes::projects::create),
        )
        .route(
            "/projects/{id}",
            get(routes::projects::detail)
                .patch(routes::projects::update)
                .delete(routes::projects::remove),
        )
        .route("/projects/reorder", post(routes::projects::reorder))
        .route("/projects/share-bulk", post(routes::projects::share_bulk))
        .route("/projects/{id}/share", post(routes::projects::share))
        .route(
            "/templates",
            get(routes::templates::list).post(routes::templates::create),
        )
        .route(
            "/templates/{id}/import",
            post(routes::templates::import_template),
        )
        .route("/templates/{id}", delete(routes::templates::remove))
        .route(
            "/projects/{id}/members/{user_id}",
            delete(routes::projects::remove_member),
        )
        .route(
            "/tasks",
            get(routes::tasks::list).post(routes::tasks::create),
        )
        .route("/tasks/search", get(routes::tasks::search))
        .route("/tasks/completed", delete(routes::tasks::purge_completed))
        .route(
            "/tasks/{id}",
            get(routes::tasks::detail)
                .patch(routes::tasks::update)
                .delete(routes::tasks::remove),
        )
        .route("/tasks/{id}/comments", post(routes::comments::create))
        .route("/reports", post(routes::moderation::report))
        .route(
            "/blocks",
            get(routes::moderation::list_blocks).post(routes::moderation::block),
        )
        .route("/blocks/{user_id}", delete(routes::moderation::unblock))
        .route("/comments/{id}", delete(routes::comments::remove))
        .route(
            "/tasks/{id}/attachments",
            post(routes::attachments::upload).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/attachments/{id}",
            get(routes::attachments::download).delete(routes::attachments::remove),
        )
        .route(
            "/import/backup",
            post(routes::import::backup).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route("/events", get(events::sse_handler))
        .route("/calendar/{token}", get(ics::feed))
        .route("/me/calendar", get(ics::my_url).post(ics::rotate))
        .route("/google/status", get(gcal::status))
        .route("/google/connect", get(gcal::connect))
        .route("/google/callback", get(gcal::callback))
        .route("/google/disconnect", post(gcal::disconnect))
        .route("/google/webhook", post(gcal::webhook))
        // The Capacitor iOS/Android shells and the macOS (Tauri) app serve the SPA
        // from these local origins and authenticate with bearer session tokens,
        // never cookies.
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list([
                    HeaderValue::from_static("capacitor://localhost"),
                    HeaderValue::from_static("https://localhost"),
                    HeaderValue::from_static("tauri://localhost"),
                ]))
                .allow_methods(Any)
                .allow_headers([
                    header::AUTHORIZATION,
                    header::CONTENT_TYPE,
                    HeaderName::from_static("x-toodue-client"),
                ]),
        );

    let static_dir =
        PathBuf::from(std::env::var("STATIC_DIR").unwrap_or_else(|_| "./static".into()));
    let spa = ServeDir::new(&static_dir).fallback(ServeFile::new(static_dir.join("index.html")));

    // Endpoints MCP clients call directly. Browser-based clients (e.g. the MCP
    // Inspector) need CORS; auth is bearer-only, so no credentials are allowed.
    let mcp_routes = Router::new()
        .route("/mcp", get(mcp::handle_get).post(mcp::handle_post))
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth::protected_resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::authorization_server_metadata),
        )
        .route(
            "/oauth/register",
            post(oauth::register).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/oauth/token", post(oauth::token))
        .route("/oauth/revoke", post(oauth::revoke))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any)
                .expose_headers([
                    axum::http::header::WWW_AUTHENTICATE,
                    axum::http::HeaderName::from_static("mcp-session-id"),
                ]),
        );

    Router::new()
        .nest("/api", api)
        .merge(mcp_routes)
        .route("/oauth/authorize", get(oauth::authorize))
        .fallback_service(spa)
        .layer(TraceLayer::new_for_http().make_span_with(|request: &axum::http::Request<_>| {
            let route = request.extensions().get::<axum::extract::MatchedPath>();
            tracing::debug_span!("request", method = %request.method(), route = route.map_or("unmatched", |r| r.as_str()))
        }))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn state() -> AppState {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("schema.sql")).execute(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (1, 'a@example.test', 'A', 'x', 'a');
             INSERT INTO sessions (token, user_id, expires_at) VALUES ('sess', 1, '2999-01-01T00:00:00.000Z');",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO api_keys (user_id, name, prefix, token_hash) VALUES (1, 'script', 'tdue_t', ?)")
            .bind(auth::hash_token("tdue_testkey"))
            .execute(&pool)
            .await
            .unwrap();
        AppState {
            db: db::Database { pool, kind: db::DbKind::Sqlite },
            hub: events::Hub::new(),
            data_dir: std::env::temp_dir(),
            http: reqwest::Client::new(),
            oauth_states: Default::default(),
            link_tokens: Default::default(),
            sowahabit_secret: None,
        }
    }

    async fn status(app: &Router, method: &str, path: &str, auth: (&str, &str)) -> StatusCode {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(auth.0, auth.1)
            .header("content-type", "application/json")
            .body(Body::from(if method == "GET" { "" } else { r#"{"path":"/google/connect","name":"k"}"# }))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn native_app_origins_pass_cors_preflight() {
        let app = router(state().await);
        for (origin, allowed) in [
            ("tauri://localhost", true),
            ("capacitor://localhost", true),
            ("https://localhost", true),
            ("https://evil.example", false),
        ] {
            let req = Request::builder()
                .method("OPTIONS")
                .uri("/api/auth/login")
                .header("origin", origin)
                .header("access-control-request-method", "POST")
                .header("access-control-request-headers", "authorization,content-type,x-toodue-client")
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            let header = |name: &str| {
                res.headers().get(name).map(|v| v.to_str().unwrap().to_ascii_lowercase()).unwrap_or_default()
            };
            if allowed {
                assert_eq!(header("access-control-allow-origin"), origin);
            } else {
                assert!(res.headers().get("access-control-allow-origin").is_none(), "{origin}");
            }
            if allowed {
                assert!(res.status().is_success(), "{origin}: {}", res.status());
                let list = |name: &str| header(name).split(',').map(|v| v.trim().to_string()).collect::<Vec<_>>();
                let methods = list("access-control-allow-methods");
                assert!(methods.iter().any(|m| m == "*" || m == "post"), "{origin}: {methods:?}");
                let headers = list("access-control-allow-headers");
                for h in ["authorization", "content-type", "x-toodue-client"] {
                    assert!(headers.iter().any(|v| v == h), "{origin}: {headers:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn login_is_rate_limited_per_email() {
        let app = router(state().await);
        let email = format!("limit-{}@example.test", auth::random_token());
        let mut statuses = Vec::new();
        for i in 0..11 {
            // Casing and surrounding spaces vary, but it's the same account.
            let variant = match i % 3 {
                0 => email.clone(),
                1 => email.to_uppercase(),
                _ => format!("  {email} "),
            };
            let req = Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"email":"{variant}","password":"wrong"}}"#)))
                .unwrap();
            statuses.push(app.clone().oneshot(req).await.unwrap().status());
        }
        // Ten wrong guesses are answered normally (emails are matched case-insensitively);
        // the eleventh is refused before any password check.
        assert!(statuses[..10].iter().all(|s| *s == StatusCode::BAD_REQUEST), "{statuses:?}");
        assert_eq!(statuses[10], StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn login_and_signup_are_rate_limited_per_source() {
        let app = router(state().await);
        // Unique peers so other tests' traffic doesn't count against these buckets.
        let n = u8::from_str_radix(&auth::random_token()[..2], 16).unwrap();
        let (a, b) = (format!("198.51.{n}.1:5000"), format!("198.51.{n}.2:5000"));
        let send = |path: &'static str, peer: String, body: String| {
            let app = app.clone();
            async move {
                let mut req = Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    // The same address either way, so the test holds whether or not
                    // TRUST_PROXY_HEADERS is set (trust itself is unit-tested in ratelimit).
                    .header("x-forwarded-for", peer.split(':').next().unwrap())
                    .body(Body::from(body))
                    .unwrap();
                req.extensions_mut()
                    .insert(axum::extract::ConnectInfo::<SocketAddr>(peer.parse().unwrap()));
                app.oneshot(req).await.unwrap().status()
            }
        };
        let login = |i: usize| format!(r#"{{"email":"ip{i}-{n}@example.test","password":"wrong"}}"#);
        for i in 0..20 {
            assert_eq!(send("/api/auth/login", a.clone(), login(i)).await, StatusCode::BAD_REQUEST);
        }
        assert_eq!(send("/api/auth/login", a.clone(), login(20)).await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(send("/api/auth/login", b.clone(), login(21)).await, StatusCode::BAD_REQUEST);

        // Sign-up: ten per hour per source (rejected bodies still count).
        let signup = r#"{"email":"bad","password":"x","name":"x"}"#.to_string();
        for _ in 0..10 {
            assert_ne!(send("/api/auth/register", b.clone(), signup.clone()).await, StatusCode::TOO_MANY_REQUESTS);
        }
        assert_eq!(send("/api/auth/register", b.clone(), signup).await, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn oauth_client_registration_is_rate_limited_per_source() {
        let app = router(state().await);
        let n = u8::from_str_radix(&auth::random_token()[..2], 16).unwrap();
        let send = |peer: String| {
            let app = app.clone();
            async move {
                let mut req = Request::builder()
                    .method("POST")
                    .uri("/oauth/register")
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", peer.split(':').next().unwrap().to_string())
                    .body(Body::from(r#"{"client_name":"T","redirect_uris":["https://example.test/cb"]}"#))
                    .unwrap();
                req.extensions_mut()
                    .insert(axum::extract::ConnectInfo::<SocketAddr>(peer.parse().unwrap()));
                app.oneshot(req).await.unwrap().status()
            }
        };
        let (a, b) = (format!("192.0.{n}.10:1"), format!("192.0.{n}.11:1"));
        for _ in 0..20 {
            assert_eq!(send(a.clone()).await, StatusCode::CREATED);
        }
        assert_eq!(send(a).await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(send(b).await, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn deleting_a_shared_project_keeps_other_owners_nested_projects() {
        let st = state().await;
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (2, 'b@example.test', 'B', 'x', 'b');
             INSERT INTO projects (id, name, owner_id) VALUES (10, 'Shared', 1);
             INSERT INTO projects (id, name, owner_id, parent_id) VALUES (11, 'Mine inside', 1, 10), (20, 'Theirs inside', 2, 10);
             INSERT INTO projects (id, name, owner_id, parent_id) VALUES (21, 'Theirs deeper', 2, 20);
             INSERT INTO project_members (project_id, user_id) VALUES (10, 1), (10, 2), (11, 1), (20, 2), (21, 2);
             INSERT INTO tasks (id, project_id, creator_id, name) VALUES (1, 20, 2, 'their work'), (2, 11, 1, 'mine');
             INSERT INTO tasks (id, project_id, creator_id, name, parent_id) VALUES (3, 20, 2, 'legacy subtask of mine', 2);",
        )
        .execute(&st.db.pool)
        .await
        .unwrap();
        let app = router(st.clone());
        let req = Request::builder()
            .method("DELETE")
            .uri("/api/projects/10")
            .header("cookie", "toodue_session=sess")
            .body(Body::empty())
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["deleted"], serde_json::json!([10, 11]));

        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, parent_id FROM projects WHERE owner_id = 2 ORDER BY id")
                .fetch_all(&st.db.pool)
                .await
                .unwrap();
        assert_eq!(rows, vec![(20, None), (21, Some(20))]);
        let tasks: Vec<(i64, Option<i64>)> = sqlx::query_as("SELECT id, parent_id FROM tasks ORDER BY id")
            .fetch_all(&st.db.pool)
            .await
            .unwrap();
        // Their subtask of a deleted task survives, detached.
        assert_eq!(tasks, vec![(1, None), (3, None)]);
    }

    #[tokio::test]
    async fn moving_tasks_keeps_subtask_trees_in_one_project() {
        let st = state().await;
        sqlx::raw_sql(
            "INSERT INTO projects (id, name, owner_id) VALUES (10, 'A', 1), (11, 'B', 1);
             INSERT INTO project_members (project_id, user_id) VALUES (10, 1), (11, 1);
             INSERT INTO tasks (id, project_id, creator_id, name) VALUES (1, 10, 1, 'parent');
             INSERT INTO tasks (id, project_id, creator_id, name, parent_id) VALUES
               (2, 10, 1, 'child', 1), (3, 10, 1, 'grandchild', 2), (4, 10, 1, 'other child', 1);",
        )
        .execute(&st.db.pool)
        .await
        .unwrap();
        let app = router(st.clone());
        let patch = |id: i64, body: &'static str| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/tasks/{id}"))
                    .header("cookie", "toodue_session=sess")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap();
                app.oneshot(req).await.unwrap().status()
            }
        };
        let rows = || async {
            sqlx::query_as::<_, (i64, i64, Option<i64>)>(
                "SELECT id, project_id, parent_id FROM tasks ORDER BY id",
            )
            .fetch_all(&st.db.pool)
            .await
            .unwrap()
        };

        // Moving the parent takes every level of subtask along.
        assert_eq!(patch(1, r#"{"project_id":11}"#).await, StatusCode::OK);
        assert_eq!(
            rows().await,
            vec![(1, 11, None), (2, 11, Some(1)), (3, 11, Some(2)), (4, 11, Some(1))]
        );
        // Older data can hold a subtask in a project the mover can't see: then the move is
        // refused rather than pulling that subtask along.
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (2, 'p@example.test', 'P', 'x', 'p');
             INSERT INTO projects (id, name, owner_id) VALUES (12, 'Private', 2);
             INSERT INTO project_members (project_id, user_id) VALUES (12, 2);
             INSERT INTO tasks (id, project_id, creator_id, name, parent_id) VALUES (5, 12, 2, 'private', 4);",
        )
        .execute(&st.db.pool)
        .await
        .unwrap();
        assert_eq!(patch(1, r#"{"project_id":10}"#).await, StatusCode::FORBIDDEN);
        sqlx::query("DELETE FROM tasks WHERE id = 5").execute(&st.db.pool).await.unwrap();

        // Moving a subtask alone detaches it (with its own subtasks) from its parent.
        assert_eq!(patch(2, r#"{"project_id":10}"#).await, StatusCode::OK);
        assert_eq!(
            rows().await,
            vec![(1, 11, None), (2, 10, None), (3, 10, Some(2)), (4, 11, Some(1))]
        );
    }

    #[tokio::test]
    async fn project_list_includes_each_projects_members() {
        let st = state().await;
        sqlx::raw_sql(
            "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES (2, 'b@example.test', 'Bea', 'x', 'b'), (3, 'c@example.test', 'Cy', 'x', 'c');
             INSERT INTO projects (id, name, owner_id) VALUES (10, 'Mine', 1), (20, 'Shared', 2), (30, 'Not mine', 3);
             INSERT INTO project_members (project_id, user_id, role) VALUES
               (10, 1, 'owner'), (20, 2, 'owner'), (20, 1, 'member'), (30, 3, 'owner');",
        )
        .execute(&st.db.pool)
        .await
        .unwrap();
        let req = Request::builder()
            .uri("/api/projects")
            .header("cookie", "toodue_session=sess")
            .body(Body::empty())
            .unwrap();
        let res = router(st).oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(res.into_body(), 1 << 16).await.unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        let members = |id: i64| -> Vec<String> {
            list.iter()
                .find(|p| p["id"] == id)
                .unwrap()["members"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(members(10), ["A"]);
        assert_eq!(members(20), ["Bea", "A"]); // owner first, then by name
        assert!(list.iter().all(|p| p["id"] != 30));
    }

    #[tokio::test]
    async fn native_event_stream_opens_with_a_one_use_link_token() {
        let app = router(state().await);
        let req = Request::builder()
            .method("POST")
            .uri("/api/auth/link-token")
            .header("authorization", "Bearer sess")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"path":"/events"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let token = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let open = |token: String| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .uri(format!("/api/events?link_token={token}"))
                    .body(Body::empty())
                    .unwrap();
                app.oneshot(req).await.unwrap().status()
            }
        };
        assert_eq!(open(token.clone()).await, StatusCode::OK);
        assert_eq!(open(token).await, StatusCode::UNAUTHORIZED); // spent
    }

    #[tokio::test]
    async fn api_keys_are_refused_on_account_routes_but_work_on_resources() {
        let app = router(state().await);
        let key = ("authorization", "Bearer tdue_testkey");
        for (method, path) in [
            ("GET", "/api/api-keys"),
            ("POST", "/api/api-keys"),
            ("POST", "/api/auth/link-token"),
            ("GET", "/api/me/calendar"),
            ("POST", "/api/me/calendar"),
            ("GET", "/api/oauth/connections"),
            ("GET", "/api/google/status"),
            ("POST", "/api/google/disconnect"),
            ("GET", "/api/google/connect"),
            ("DELETE", "/api/api-keys/1"),
            ("GET", "/api/oauth/requests/req"),
            ("POST", "/api/oauth/requests/req"),
            ("DELETE", "/api/oauth/connections/1"),
            ("DELETE", "/api/auth/me"),
        ] {
            assert_eq!(status(&app, method, path, key).await, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
        assert_eq!(status(&app, "GET", "/api/tasks", key).await, StatusCode::OK);
        assert_eq!(status(&app, "GET", "/api/me", key).await, StatusCode::OK);

        // A signed-in person still reaches them, from the web (cookie) or a native app (bearer).
        let cookie = ("cookie", "toodue_session=sess");
        let native = ("authorization", "Bearer sess");
        assert_eq!(status(&app, "GET", "/api/api-keys", cookie).await, StatusCode::OK);
        assert_eq!(status(&app, "GET", "/api/api-keys", native).await, StatusCode::OK);
        assert_eq!(status(&app, "POST", "/api/auth/link-token", native).await, StatusCode::OK);

        // The native app's browser handoff: a one-use link token opens Google connect.
        let req = Request::builder()
            .method("POST")
            .uri("/api/auth/link-token")
            .header("authorization", "Bearer sess")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"path":"/google/connect"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let token = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        let path = format!("/api/google/connect?link_token={token}");
        assert_ne!(status(&app, "GET", &path, ("x-none", "1")).await, StatusCode::UNAUTHORIZED);
    }
}
