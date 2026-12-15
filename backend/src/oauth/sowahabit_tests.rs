use super::*;
use axum::body::{to_bytes, Bytes};
use sqlx::any::AnyPoolOptions;

const CALLBACK: &str = "https://app.sowahabit.com/api/toodue/oauth/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const SECRET: &str = "c871dbd3eb78a1082dde0365659a4c182ef24c43aa6135dc37feb7629c6e746cd";

async fn fixture() -> AppState {
    sqlx::any::install_default_drivers();
    let pool = AnyPoolOptions::new()
        .max_connections(5)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("PRAGMA foreign_keys = ON")
                    .execute(&mut *conn)
                    .await?;
                sqlx::query("PRAGMA busy_timeout = 5000")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&format!(
            "sqlite:file:{}?mode=memory&cache=shared",
            random_token()
        ))
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO users (id, email, name, password_hash, ics_token) VALUES
           (1, 'one@example.test', 'One', 'unused', 'one'), (2, 'two@example.test', 'Two', 'unused', 'two');
         INSERT INTO projects (id, owner_id, name, is_inbox) VALUES
           (11, 1, 'Inbox', 1), (22, 2, 'Inbox', 1), (33, 2, 'Shared', 0);
         INSERT INTO project_members (project_id, user_id) VALUES (11, 1), (22, 2), (33, 1), (33, 2);
         INSERT INTO tasks (id, project_id, creator_id, name, completed_at) VALUES
           (100, 33, 2, 'Linked', '2026-01-01T00:00:00.000Z'), (101, 22, 2, 'Private', NULL);
         INSERT INTO oauth_clients (id, name, redirect_uris) VALUES
           ('tdc_test', 'Public', '[\"https://example.test/callback\"]');"
    ).execute(&pool).await.unwrap();
    AppState {
        db: crate::db::Database {
            pool,
            kind: crate::db::DbKind::Sqlite,
        },
        hub: crate::events::Hub::new(),
        data_dir: std::env::temp_dir(),
        http: reqwest::Client::new(),
        oauth_states: Default::default(),
        link_tokens: Default::default(),
        sowahabit_secret: SowahabitSecret::from_value(SECRET),
    }
}

fn user() -> SessionUser {
    SessionUser(User {
        id: 1,
        email: "one@example.test".into(),
        name: "One".into(),
    })
}

fn params(entries: &[(&str, &str)]) -> HashMap<String, String> {
    entries
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn start(st: &AppState, overrides: &[(&str, &str)]) -> Response {
    let challenge = pkce_challenge(VERIFIER);
    let mut query = params(&[
        ("client_id", "sowahabit"),
        ("redirect_uri", CALLBACK),
        ("scope", "sowahabit_tasks"),
        ("response_type", "code"),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("resource", "https://app.toodue.com/mcp"),
        ("state", "caller-state"),
    ]);
    query.extend(params(overrides));
    authorize(State(st.clone()), HeaderMap::new(), Query(query)).await
}

fn location(response: &Response) -> &str {
    response.headers()[header::LOCATION].to_str().unwrap()
}

fn query_value(url: &str, key: &str) -> String {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .unwrap()
        .1
        .into_owned()
}

async fn consent(st: &AppState, scopes: &[&str]) -> String {
    let response = start(st, &[]).await;
    let id = location(&response)
        .strip_prefix("/connect?request=")
        .unwrap()
        .to_string();
    let info = request_info(State(st.clone()), user(), Path(id.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(info["client_name"], "SowaHabit");
    assert_eq!(info["scopes"], json!(["sowahabit_tasks"]));
    decide(
        State(st.clone()),
        user(),
        Path(id),
        Json(Decision {
            approve: true,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        }),
    )
    .await
    .unwrap()
    .0["redirect_to"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn code(st: &AppState) -> String {
    let callback = consent(st, &["sowahabit_tasks"]).await;
    assert_eq!(callback.split('?').next(), Some(CALLBACK));
    assert_eq!(query_value(&callback, "state"), "caller-state");
    query_value(&callback, "code")
}

async fn exchange(st: &AppState, code: &str, overrides: &[(&str, &str)]) -> Response {
    let mut form = params(&[
        ("client_id", "sowahabit"),
        ("client_secret", SECRET),
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", CALLBACK),
        ("code_verifier", VERIFIER),
    ]);
    form.extend(params(overrides));
    token(State(st.clone()), Form(form)).await.into_response()
}

async fn refresh(st: &AppState, refresh_token: &str, overrides: &[(&str, &str)]) -> Response {
    let mut form = params(&[
        ("client_id", "sowahabit"),
        ("client_secret", SECRET),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ]);
    form.extend(params(overrides));
    token(State(st.clone()), Form(form)).await.into_response()
}

async fn revoke_handle(st: &AppState, handle: &str, secret: &str) -> Response {
    revoke(
        State(st.clone()),
        Form(params(&[
            ("client_id", "sowahabit"),
            ("client_secret", secret),
            ("token", handle),
        ])),
    )
    .await
    .into_response()
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}

async fn failure(response: Response, error: &str) {
    assert!(response.status().is_client_error());
    assert_eq!(body(response).await["error"], error);
}

#[tokio::test]
async fn enforces_registration_authorization_and_explicit_consent() {
    let mut st = fixture().await;
    // An older binary reads only this record and cannot authorize any redirect.
    let stored = load_client(&st, sowahabit::CLIENT_ID)
        .await
        .unwrap()
        .unwrap();
    assert!(stored.redirect_uris.is_empty());
    for redirect in [
        "",
        "https://app.sowahabit.com:443/api/toodue/oauth/callback",
        "https://wrong.test/callback",
    ] {
        let response = start(&st, &[("redirect_uri", redirect)]).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(header::LOCATION));
    }
    for (overrides, error) in [
        (vec![("scope", "sowahabit_tasks read")], "invalid_scope"),
        (vec![("scope", "")], "invalid_scope"),
        (vec![("code_challenge_method", "plain")], "invalid_request"),
        (vec![("code_challenge", "short")], "invalid_request"),
        (
            vec![("resource", "https://wrong.test/mcp")],
            "invalid_target",
        ),
        (
            vec![
                ("client_id", "tdc_test"),
                ("redirect_uri", "https://example.test/callback"),
                ("resource", ""),
                ("scope", "read sowahabit_tasks"),
            ],
            "invalid_scope",
        ),
    ] {
        assert_eq!(
            query_value(location(&start(&st, &overrides).await), "error"),
            error
        );
    }
    let attempt = register(
        State(st.clone()),
        crate::ratelimit::ClientIp("192.0.2.1".into()),
        Json(RegisterBody {
            client_id: Some("sowahabit".into()),
            scope: None,
            client_name: Some("SowaHabit".into()),
            client_uri: None,
            redirect_uris: vec![CALLBACK.into()],
        }),
    )
    .await;
    assert!(attempt.is_err());
    let escalation = register(
        State(st.clone()),
        crate::ratelimit::ClientIp("192.0.2.1".into()),
        Json(RegisterBody {
            client_id: None,
            scope: Some("read sowahabit_tasks".into()),
            client_name: Some("Public app".into()),
            client_uri: None,
            redirect_uris: vec!["https://example.test/callback".into()],
        }),
    )
    .await
    .err()
    .unwrap()
    .into_response();
    failure(escalation, "invalid_scope").await;
    let response = register(
        State(st.clone()),
        crate::ratelimit::ClientIp("192.0.2.1".into()),
        Json(RegisterBody {
            client_id: None,
            scope: None,
            client_name: Some("Public app".into()),
            client_uri: None,
            redirect_uris: vec!["https://example.test/callback".into()],
        }),
    )
    .await
    .unwrap_or_else(|_| panic!("register failed"))
    .1
     .0;
    assert_ne!(response["client_id"], "sowahabit");
    assert!(!str_field(&response, "scope").contains("sowahabit_tasks"));
    assert_eq!(
        query_value(&consent(&st, &[]).await, "error"),
        "access_denied"
    );
    assert_eq!(
        query_value(&consent(&st, &["sowahabit_tasks", "write"]).await, "error"),
        "access_denied"
    );
    st.sowahabit_secret = SowahabitSecret::from_value("a".repeat(64).as_str());
    assert_eq!(start(&st, &[]).await.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn single_winner_exchange_rotation_and_family_local_revocation() {
    let st = fixture().await;
    let first_code = code(&st).await;
    for secret in ["", "wrong"] {
        failure(
            exchange(&st, &first_code, &[("client_secret", secret)]).await,
            "invalid_client",
        )
        .await;
    }
    for overrides in [
        vec![("redirect_uri", "")],
        vec![(
            "redirect_uri",
            "https://app.sowahabit.com/api/toodue/oauth/callback?extra=1",
        )],
        vec![("code_verifier", "invalid")],
        vec![("client_id", "tdc_test")],
    ] {
        failure(
            exchange(&st, &first_code, &overrides).await,
            "invalid_grant",
        )
        .await;
    }
    let (a, b) = tokio::join!(
        exchange(&st, &first_code, &[]),
        exchange(&st, &first_code, &[])
    );
    let (winner, loser) = if a.status().is_success() {
        (a, b)
    } else {
        (b, a)
    };
    failure(loser, "invalid_grant").await;
    let first = body(winner).await;
    assert_eq!(first["scope"], "sowahabit_tasks");
    assert_eq!(first["token_type"], "Bearer");
    assert_eq!(first["expires_in"], 3600);
    let old_refresh = str_field(&first, "refresh_token");
    let handle = str_field(&first, "revocation_token");
    let stored_handle: String =
        sqlx::query_scalar("SELECT revocation_hash FROM oauth_sowahabit_families")
            .fetch_one(&st.db.pool)
            .await
            .unwrap();
    assert_eq!(stored_handle, hash_token(handle));
    let mut disabled = st.clone();
    disabled.sowahabit_secret = None;
    assert!(
        access_from_token(&disabled, str_field(&first, "access_token"))
            .await
            .unwrap()
            .is_none()
    );
    failure(refresh(&disabled, old_refresh, &[]).await, "invalid_client").await;
    failure(
        revoke_handle(&disabled, handle, SECRET).await,
        "invalid_client",
    )
    .await;
    failure(
        refresh(&st, old_refresh, &[("scope", "sowahabit_tasks write")]).await,
        "invalid_scope",
    )
    .await;
    failure(
        refresh(&st, old_refresh, &[("client_id", "tdc_test")]).await,
        "invalid_grant",
    )
    .await;
    failure(revoke_handle(&st, handle, "wrong").await, "invalid_client").await;
    let missing_client = revoke(
        State(st.clone()),
        Form(params(&[("token", handle), ("client_secret", SECRET)])),
    )
    .await
    .into_response();
    failure(missing_client, "invalid_client").await;
    let (a, b) = tokio::join!(
        refresh(&st, old_refresh, &[]),
        refresh(&st, old_refresh, &[])
    );
    let (winner, loser) = if a.status().is_success() {
        (a, b)
    } else {
        (b, a)
    };
    failure(loser, "invalid_grant").await;
    let rotated = body(winner).await;
    assert_eq!(rotated["revocation_token"], handle);
    let replacement = body(exchange(&st, &code(&st).await, &[]).await).await;
    assert_ne!(replacement["revocation_token"], handle);
    let rotated_refresh = str_field(&rotated, "refresh_token");
    let (raced, revoked) = tokio::join!(
        refresh(&st, rotated_refresh, &[]),
        revoke_handle(&st, handle, SECRET)
    );
    assert_eq!(revoked.status(), StatusCode::OK);
    if raced.status().is_success() {
        let raced = body(raced).await;
        assert!(access_from_token(&st, str_field(&raced, "access_token"))
            .await
            .unwrap()
            .is_none());
        failure(
            refresh(&st, str_field(&raced, "refresh_token"), &[]).await,
            "invalid_grant",
        )
        .await;
    } else {
        failure(raced, "invalid_grant").await;
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM oauth_sowahabit_tokens WHERE revocation_hash = ?")
            .bind(hash_token(handle))
            .fetch_one(&st.db.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        revoke_handle(&st, handle, SECRET).await.status(),
        StatusCode::OK
    );
    for token in [&first, &rotated] {
        assert!(access_from_token(&st, str_field(token, "access_token"))
            .await
            .unwrap()
            .is_none());
        failure(
            refresh(&st, str_field(token, "refresh_token"), &[]).await,
            "invalid_grant",
        )
        .await;
    }
    assert!(
        access_from_token(&st, str_field(&replacement, "access_token"))
            .await
            .unwrap()
            .is_some()
    );
}

async fn mcp(st: &AppState, access: &str, method: &str, params: Value) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {access}").parse().unwrap(),
    );
    crate::mcp::handle_post(
        State(st.clone()),
        headers,
        Bytes::from(
            json!({
                "jsonrpc": "2.0", "id": 1, "method": method, "params": params
            })
            .to_string(),
        ),
    )
    .await
}

async fn call(st: &AppState, access: &str, name: &str, arguments: Value) -> Value {
    body(
        mcp(
            st,
            access,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
        .await,
    )
    .await
}

fn content(response: Value) -> Value {
    let content = response["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    serde_json::from_str(str_field(&content[0], "text")).unwrap()
}

#[tokio::test]
async fn scoped_mcp_tools_enforce_the_contract() {
    let st = fixture().await;
    let tokens = body(exchange(&st, &code(&st).await, &[]).await).await;
    let access = str_field(&tokens, "access_token");
    use axum::extract::FromRequestParts;
    let (mut parts, _) = axum::http::Request::builder()
        .uri("/api/me")
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .body(())
        .unwrap()
        .into_parts();
    let rest = crate::auth::ApiUser::from_request_parts(&mut parts, &st).await;
    assert!(rest.is_err());
    let tools_response = mcp(&st, access, "tools/list", json!({})).await;
    assert!(!tools_response.headers().contains_key("mcp-session-id"));
    let tools = body(tools_response).await;
    let mut names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| str_field(t, "name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "toodue_sowahabit_create_task",
            "toodue_sowahabit_get_task",
            "toodue_sowahabit_inbox",
            "toodue_sowahabit_me"
        ]
    );
    assert_eq!(
        content(call(&st, access, "toodue_sowahabit_me", json!({})).await),
        json!({"id": 1})
    );
    assert_eq!(
        content(call(&st, access, "toodue_sowahabit_inbox", json!({})).await),
        json!({"id": 11})
    );
    let creation = content(
        call(
            &st,
            access,
            "toodue_sowahabit_create_task",
            json!({"name": "A task", "project_id": 11}),
        )
        .await,
    );
    assert_eq!(creation["name"], "A task");
    assert_eq!(creation["project_id"], 11);
    assert_eq!(creation["creator_id"], 1);
    let created = crate::routes::tasks::fetch_task(&st.db.pool, creation["id"].as_i64().unwrap())
        .await
        .unwrap();
    assert_eq!(creation, serde_json::to_value(created).unwrap());
    assert_eq!(
        content(
            call(
                &st,
                access,
                "toodue_sowahabit_get_task",
                json!({"id": creation["id"]})
            )
            .await
        ),
        json!({"task": {"id": creation["id"], "completed_at": null}})
    );
    assert_eq!(
        content(call(&st, access, "toodue_sowahabit_get_task", json!({"id": 100})).await),
        json!({"task": {"id": 100, "completed_at": "2026-01-01T00:00:00.000Z"}})
    );
    for (tool, args) in [
        (
            "toodue_sowahabit_create_task",
            json!({"name": "Bad", "project_id": 33}),
        ),
        (
            "toodue_sowahabit_create_task",
            json!({"name": "Bad", "project_id": 11, "parent_id": 100}),
        ),
        ("toodue_sowahabit_get_task", json!({"id": 101})),
        ("toodue_list_tasks", json!({})),
        ("toodue_create_task", json!({})),
        ("toodue_delete_task", json!({})),
    ] {
        assert_eq!(
            call(&st, access, tool, args).await["result"]["isError"],
            true
        );
    }
    sqlx::query(
        "INSERT INTO api_keys (user_id, name, token_hash, prefix) VALUES (1, 'Test', ?, 'test')",
    )
    .bind(hash_token("test-api-key"))
    .execute(&st.db.pool)
    .await
    .unwrap();
    let legacy = body(mcp(&st, "test-api-key", "tools/list", json!({})).await).await;
    assert!(legacy["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| !str_field(t, "name").contains("sowahabit")));
    assert_eq!(
        call(&st, "test-api-key", "toodue_sowahabit_me", json!({})).await["result"]["isError"],
        true
    );
}

#[tokio::test]
async fn token_issuance_failure_rolls_back_consumption_and_partial_writes() {
    let st = fixture().await;
    let code = code(&st).await;
    let reject_refresh = || async {
        sqlx::query(
            "CREATE TRIGGER reject_refresh BEFORE INSERT ON oauth_sowahabit_tokens              WHEN NEW.kind = 'refresh' BEGIN SELECT RAISE(ABORT, 'test issuance failure'); END",
        )
        .execute(&st.db.pool).await.unwrap();
    };
    let allow_refresh = || async {
        sqlx::query("DROP TRIGGER reject_refresh")
            .execute(&st.db.pool)
            .await
            .unwrap();
    };
    let token_count = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM oauth_sowahabit_tokens")
            .fetch_one(&st.db.pool)
            .await
            .unwrap()
    };

    reject_refresh().await;
    let response = exchange(&st, &code, &[]).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(token_count().await, 0);
    let families: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM oauth_sowahabit_families")
        .fetch_one(&st.db.pool)
        .await
        .unwrap();
    assert_eq!(families, 0);

    allow_refresh().await;
    let initial = body(exchange(&st, &code, &[]).await).await;
    let refresh_token = str_field(&initial, "refresh_token");
    reject_refresh().await;
    let response = refresh(&st, refresh_token, &[]).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(token_count().await, 2);

    allow_refresh().await;
    let rotated = body(refresh(&st, refresh_token, &[]).await).await;
    assert_eq!(rotated["revocation_token"], initial["revocation_token"]);
    assert_eq!(token_count().await, 3);
}

#[tokio::test]
async fn legacy_public_flow_stays_broad_and_outside_the_sowahabit_scope() {
    let st = fixture().await;
    let authorized = start(
        &st,
        &[
            ("client_id", "tdc_test"),
            ("redirect_uri", "https://example.test/callback"),
            ("scope", "read write"),
            ("resource", ""),
        ],
    )
    .await;
    let id = location(&authorized)
        .strip_prefix("/connect?request=")
        .unwrap();
    let info = request_info(State(st.clone()), user(), Path(id.into()))
        .await
        .unwrap()
        .0;
    assert_eq!(info["scopes"], json!(["read", "write"]));
    let callback = decide(
        State(st.clone()),
        user(),
        Path(id.into()),
        Json(Decision {
            approve: true,
            scopes: vec!["write".into(), "sowahabit_tasks".into()],
        }),
    )
    .await
    .unwrap()
    .0;
    let public_code = query_value(str_field(&callback, "redirect_to"), "code");
    // Approval is remembered on the client, so cleanup keeps it even after a disconnect.
    let authorized: i64 = sqlx::query_scalar("SELECT authorized FROM oauth_clients WHERE id = 'tdc_test'")
        .fetch_one(&st.db.pool)
        .await
        .unwrap();
    assert_eq!(authorized, 1);
    failure(exchange(&st, &public_code, &[]).await, "invalid_grant").await;
    let tokens = body(
        exchange(
            &st,
            &public_code,
            &[
                ("client_id", "tdc_test"),
                // Named at authorization, so repeated here (RFC 6749 §4.1.3).
                ("redirect_uri", "https://example.test/callback"),
                ("client_secret", ""),
            ],
        )
        .await,
    )
    .await;
    assert_eq!(tokens["scope"], "read write");
    assert!(tokens.get("revocation_token").is_none());
    let access = str_field(&tokens, "access_token");
    assert_eq!(
        call(&st, access, "toodue_sowahabit_me", json!({})).await["result"]["isError"],
        true
    );
    assert_eq!(
        content(call(&st, access, "toodue_me", json!({})).await)["email"],
        "one@example.test"
    );
    let token = str_field(&tokens, "refresh_token");
    let rotated = body(
        refresh(
            &st,
            token,
            &[("client_id", "tdc_test"), ("scope", "read sowahabit_tasks")],
        )
        .await,
    )
    .await;
    assert_eq!(rotated["scope"], "read");
    assert!(rotated.get("revocation_token").is_none());
    assert_eq!(
        revoke(State(st.clone()), Form(params(&[("token", access)])))
            .await
            .into_response()
            .status(),
        StatusCode::OK
    );
    assert!(access_from_token(&st, access).await.unwrap().is_none());
}

#[tokio::test]
async fn a_redirect_uri_named_at_authorization_must_be_repeated_at_exchange() {
    let st = fixture().await;
    sqlx::query(
        "INSERT INTO oauth_clients (id, name, redirect_uris) VALUES \
         ('tdc_multi', 'Multi', '[\"https://example.test/a\",\"https://example.test/b\"]')",
    )
    .execute(&st.db.pool)
    .await
    .unwrap();
    let code = || async {
        let authorized = start(
            &st,
            &[
                ("client_id", "tdc_multi"),
                ("redirect_uri", "https://example.test/b"),
                ("scope", "read"),
                ("resource", ""),
            ],
        )
        .await;
        let id = location(&authorized)
            .strip_prefix("/connect?request=")
            .unwrap()
            .to_string();
        let callback = decide(
            State(st.clone()),
            user(),
            Path(id),
            Json(Decision { approve: true, scopes: vec![] }),
        )
        .await
        .unwrap()
        .0;
        query_value(str_field(&callback, "redirect_to"), "code")
    };
    let public = [("client_id", "tdc_multi"), ("client_secret", "")];

    let first = code().await;
    let mut omitted = public.to_vec();
    omitted.push(("redirect_uri", ""));
    failure(exchange(&st, &first, &omitted).await, "invalid_grant").await;

    let second = code().await;
    let mut repeated = public.to_vec();
    repeated.push(("redirect_uri", "https://example.test/b"));
    let tokens = body(exchange(&st, &second, &repeated).await).await;
    assert_eq!(tokens["scope"], "read");
}

#[tokio::test]
async fn a_redirect_uri_omitted_at_authorization_may_be_omitted_at_exchange() {
    let st = fixture().await;
    // tdc_test registered exactly one redirect URI, so authorize may leave it out.
    let authorized = start(
        &st,
        &[("client_id", "tdc_test"), ("redirect_uri", ""), ("scope", "read"), ("resource", "")],
    )
    .await;
    let id = location(&authorized)
        .strip_prefix("/connect?request=")
        .unwrap()
        .to_string();
    let callback = decide(
        State(st.clone()),
        user(),
        Path(id),
        Json(Decision { approve: true, scopes: vec![] }),
    )
    .await
    .unwrap()
    .0;
    let code = query_value(str_field(&callback, "redirect_to"), "code");
    let tokens = body(
        exchange(
            &st,
            &code,
            &[("client_id", "tdc_test"), ("redirect_uri", ""), ("client_secret", "")],
        )
        .await,
    )
    .await;
    assert_eq!(tokens["scope"], "read");
}

#[tokio::test]
async fn a_single_uri_client_that_named_its_redirect_must_repeat_it() {
    let st = fixture().await;
    let authorized = start(
        &st,
        &[
            ("client_id", "tdc_test"),
            ("redirect_uri", "https://example.test/callback"),
            ("scope", "read"),
            ("resource", ""),
        ],
    )
    .await;
    let id = location(&authorized)
        .strip_prefix("/connect?request=")
        .unwrap()
        .to_string();
    let callback = decide(
        State(st.clone()),
        user(),
        Path(id),
        Json(Decision { approve: true, scopes: vec![] }),
    )
    .await
    .unwrap()
    .0;
    let code = query_value(str_field(&callback, "redirect_to"), "code");
    failure(
        exchange(&st, &code, &[("client_id", "tdc_test"), ("redirect_uri", ""), ("client_secret", "")]).await,
        "invalid_grant",
    )
    .await;
}
