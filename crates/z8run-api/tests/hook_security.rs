//! HTTP-level regression tests for the hook and flow-ownership fixes from the
//! 2026-09-18 security audit (A-01, A-02, A-05, A-06, A-09).
//!
//! The whole scenario runs in ONE test on ONE `AppState`: the `http-out`
//! responder map and the rate limiters are process-wide `OnceLock`s, so only
//! the first state built in a process is wired to them.

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use z8run_api::{build_router, state::AppState};
use z8run_storage::credential_vault::{CredentialVault, PgCredentialVault, SqliteCredentialVault};
use z8run_storage::postgres::PgStorage;
use z8run_storage::repository::{ExecutionRepository, FlowRepository, UserRepository};
use z8run_storage::sqlite::SqliteStorage;

type Backends = (
    Arc<dyn FlowRepository>,
    Arc<dyn UserRepository>,
    Arc<dyn ExecutionRepository>,
    Arc<dyn CredentialVault>,
);

/// PostgreSQL when `Z8_TEST_POSTGRES_URL` names a disposable test database
/// (the CI Postgres job sets it; R-05), otherwise in-memory SQLite. The
/// Postgres database is wiped first, so its name must contain "test".
async fn backends() -> Backends {
    if let Ok(url) = std::env::var("Z8_TEST_POSTGRES_URL") {
        let database = url
            .rsplit('/')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("");
        assert!(
            database.contains("test"),
            "refusing to wipe '{database}': Z8_TEST_POSTGRES_URL must name a test database"
        );
        let pool = sqlx::PgPool::connect(&url).await.expect("connect postgres");
        sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
            .execute(&pool)
            .await
            .expect("reset schema");
        let pg = Arc::new(PgStorage::new(&url).await.expect("connect postgres"));
        pg.migrate().await.expect("migrate");
        let vault = Arc::new(PgCredentialVault::new(
            pg.pool().clone(),
            "test-vault-secret",
        ));
        eprintln!("hook_security: running on PostgreSQL ({database})");
        return (pg.clone(), pg.clone(), pg, vault);
    }

    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    let storage = Arc::new(SqliteStorage::from_pool(pool.clone()));
    storage.migrate().await.expect("migrate");
    let vault = Arc::new(SqliteCredentialVault::new(pool, "test-vault-secret"));
    (storage.clone(), storage.clone(), storage, vault)
}

#[derive(Default)]
struct ScriptedModel {
    responses: std::sync::Mutex<std::collections::VecDeque<String>>,
    calls: std::sync::Mutex<Vec<(String, Option<Value>)>>,
    hold: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}
impl ScriptedModel {
    fn push(&self, value: Value) {
        self.responses.lock().unwrap().push_back(value.to_string());
    }
}
#[async_trait::async_trait]
impl z8run_api::draft_model::DraftModel for ScriptedModel {
    async fn propose(
        &self,
        instruction: &str,
        shape: Option<Value>,
    ) -> Result<String, z8run_api::draft_model::DraftModelError> {
        self.calls.lock().unwrap().push((instruction.into(), shape));
        if self.hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(z8run_api::draft_model::DraftModelError)
    }
}

async fn test_app() -> (Router, Arc<AppState>, Arc<ScriptedModel>) {
    // 0 disables a limiter (SEC-006); keep the suite from being throttled.
    for var in [
        "Z8_RATE_LIMIT_API",
        "Z8_RATE_LIMIT_AUTH",
        "Z8_RATE_LIMIT_HOOK",
    ] {
        std::env::set_var(var, "0");
    }
    // Tight hook limits so A-06 is observable quickly (read in AppState::new).
    std::env::set_var("Z8_HOOK_MAX_BODY_BYTES", "4096");
    std::env::set_var("Z8_HOOK_MAX_CONCURRENCY", "1");
    std::env::set_var("Z8_HOOK_TIMEOUT_SECS", "1");
    // Allow the disposable loopback model used by the LLM routing regression.
    std::env::set_var("Z8_EGRESS_POLICY", "strict");
    std::env::set_var("Z8_EGRESS_ALLOW", "127.0.0.1");

    // A single shared connection keeps the in-memory database alive.
    let (flows, users, executions, vault) = backends().await;
    let model = Arc::new(ScriptedModel::default());
    let state = Arc::new(
        AppState::new(
            flows,
            users,
            executions,
            vault,
            "integration-test-jwt-secret".to_string(),
            0,
        )
        .with_draft_model(model.clone())
        .with_draft_concurrency(z8run_api::draft_model::DraftConcurrency::new(1).unwrap()),
    );
    z8run_core::nodes::register_builtin_nodes(&state.engine).await;
    (build_router(Arc::clone(&state)), state, model)
}

/// Sends a request and returns `(status, json body or Null)`.
async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();

    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Registers a user and returns their session token.
///
/// The token is only issued in the HttpOnly `z8_session` cookie (A-09), so it
/// is read from `Set-Cookie`; the JSON body must not carry it.
async fn register(app: &Router, name: &str) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/auth/register")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "email": format!("{name}@example.com"),
                "username": name,
                "password": "password123",
            })
            .to_string(),
        ))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "register {name}");

    let cookie = res
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("session cookie")
        .to_string();
    assert!(
        cookie.contains("HttpOnly"),
        "session cookie must be HttpOnly"
    );

    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        body.get("token").is_none(),
        "the JWT must not be exposed in the response body: {body}"
    );
    assert_eq!(body["user"]["username"], name);

    cookie
        .split(';')
        .next()
        .and_then(|kv| kv.strip_prefix("z8_session="))
        .expect("z8_session value")
        .to_string()
}

fn trigger(id: &str, path: &str, auth: Value) -> Value {
    let mut config = json!({"method": "POST", "path": path});
    config
        .as_object_mut()
        .unwrap()
        .extend(auth.as_object().unwrap().clone());
    json!({"id": id, "data": {"type": "webhook-trigger", "label": id, "config": config}})
}

fn http_out(id: &str, status: u16) -> Value {
    json!({"id": id, "data": {"type": "http-out", "label": id, "config": {"statusCode": status}}})
}

fn edge(source: &str, target: &str) -> Value {
    json!({"source": source, "target": target})
}

/// Creates a flow owned by `token` and saves the given canvas. Returns its id.
async fn create_flow(app: &Router, token: &str, nodes: Vec<Value>, edges: Vec<Value>) -> String {
    let (status, body) = send(
        app,
        "POST",
        "/api/v1/flows",
        Some(token),
        Some(json!({"name": "hooks"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create flow: {body}");
    let id = body["id"].as_str().unwrap().to_string();
    save_canvas(app, token, &id, nodes, edges).await;
    id
}

async fn save_canvas(app: &Router, token: &str, id: &str, nodes: Vec<Value>, edges: Vec<Value>) {
    let (status, body) = send(
        app,
        "PUT",
        &format!("/api/v1/flows/{id}"),
        Some(token),
        Some(json!({"canvas_nodes": nodes, "canvas_edges": edges})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "save canvas: {body}");
}

async fn deploy(app: &Router, token: &str, id: &str) -> (StatusCode, Value) {
    send(
        app,
        "POST",
        &format!("/api/v1/flows/{id}/start"),
        Some(token),
        None,
    )
    .await
}

async fn hook(app: &Router, id: &str, path: &str, bearer: Option<&str>) -> StatusCode {
    send(
        app,
        "POST",
        &format!("/hook/{id}{path}"),
        bearer,
        Some(json!({})),
    )
    .await
    .0
}

/// Two triggers with different auth policies, each wired to its own
/// `http-out` so the response status reveals which branch actually ran.
fn two_trigger_canvas(open_status: u16) -> (Vec<Value>, Vec<Value>) {
    (
        vec![
            trigger("t_open", "/open", json!({"authType": "none"})),
            http_out("out_open", open_status),
            trigger(
                "t_secure",
                "/secure",
                json!({"authType": "bearer", "authToken": "s3cret"}),
            ),
            http_out("out_secure", 202),
            trigger("t_magic", "/magic", json!({"authType": "magic"})),
            http_out("out_magic", 203),
        ],
        vec![
            edge("t_open", "out_open"),
            edge("t_secure", "out_secure"),
            edge("t_magic", "out_magic"),
        ],
    )
}

async fn await_execution(app: &Router, token: &str, flow: &str, trace_id: &Value) -> Value {
    let path = format!("/api/v1/flows/{flow}/executions");
    for _ in 0..100 {
        let (status, body) = send(app, "GET", &path, Some(token), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if let Some(record) = body["executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["trace_id"] == *trace_id && record["status"] != "running")
        {
            return record.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("run {trace_id} did not finish");
}

async fn check_google_sheets_vault_persistence(app: &Router, alice: &str) {
    let reference = "vault:google-sheets-fixture";
    let fixture_token = "sheets-fixture-token-only";
    assert_eq!(
        send(
            app,
            "POST",
            "/api/v1/vault",
            Some(alice),
            Some(json!({"key":"google-sheets-fixture","value":fixture_token}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let ranges = "Sheet1!A1:B2\nInputs!C1:C3";
    let node = |token| {
        json!({"id":"sheets","data":{"type":"google-sheets",
        "config":{"spreadsheetId":"book_123","range":ranges,"token":token}}})
    };
    let id = create_flow(app, alice, vec![node(reference)], vec![]).await;
    let path = format!("/api/v1/flows/{id}");
    assert_eq!(
        send(
            app,
            "PUT",
            &path,
            Some(alice),
            Some(json!({"canvas_nodes":[node(fixture_token)],"canvas_edges":[]}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, persisted) = send(app, "GET", &path, Some(alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        persisted["canvas_nodes"][0]["data"]["config"]["token"],
        reference
    );
    assert_eq!(
        persisted["canvas_nodes"][0]["data"]["config"]["range"],
        ranges
    );
    assert!(!persisted.to_string().contains(fixture_token));

    let (status, exported) = send(app, "GET", &format!("{path}/export"), Some(alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        exported["flow"]["canvas_nodes"][0]["data"]["config"]["token"],
        reference
    );
    assert_eq!(
        exported["flow"]["canvas_nodes"][0]["data"]["config"]["range"],
        ranges
    );
    assert!(!exported.to_string().contains(fixture_token));
    let (status, imported) = send(
        app,
        "POST",
        "/api/v1/flows/import",
        Some(alice),
        Some(exported.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(imported["status"], "idle");
    let mut invalid = exported;
    invalid["flow"]["canvas_nodes"][0]["data"]["config"]["token"] = fixture_token.into();
    assert_eq!(
        send(
            app,
            "POST",
            "/api/v1/flows/import",
            Some(alice),
            Some(invalid)
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

async fn check_pinned_retry_revision(app: &Router, state: &AppState, alice: &str, bob: &str) {
    let owner = state
        .user_storage
        .get_user_by_username("alice")
        .await
        .unwrap()
        .id;
    let other = state
        .user_storage
        .get_user_by_username("bob")
        .await
        .unwrap()
        .id;
    let flow = create_flow(
        app, alice,
        vec![json!({"id":"batch","data":{"type":"batch","label":"Do not retain this label","config":{"size":4}}})],
        vec![],
    ).await;
    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    let path = format!("/api/v1/flows/{flow}");
    let (_, original) = send(app, "GET", &path, Some(alice), None).await;
    let start_path = format!("{path}/start?capture_retry_revision=true");
    let revision = original["updated_at"].as_str().unwrap();
    let previous_mode = json!({"mode":"previous_revision"});

    let (status, ordinary) = deploy(app, alice, &flow).await;
    assert_eq!(status, StatusCode::OK, "{ordinary}");
    let failed = await_execution(app, alice, &flow, &ordinary["trace_id"]).await;
    let retry_path = |execution: &Value| {
        format!(
            "{path}/executions/{}/retry",
            execution["id"].as_str().unwrap()
        )
    };
    assert_eq!(
        send(
            app,
            "POST",
            &retry_path(&failed),
            Some(alice),
            Some(previous_mode.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT,
        "old executions cannot acquire a historical revision retrospectively"
    );

    let history_path = format!("{path}/executions");
    let (_, before_capture) = send(app, "GET", &history_path, Some(alice), None).await;
    assert_eq!(
        before_capture["previous_revision_retries"][failed["id"].as_str().unwrap()],
        json!({"revision":null,"status":"not_retained"})
    );
    assert_eq!(
        send(app, "GET", &history_path, Some(bob), None).await.0,
        StatusCode::NOT_FOUND
    );

    let (status, captured) = send(app, "POST", &start_path, Some(alice), None).await;
    assert_eq!(status, StatusCode::OK, "{captured}");
    assert_eq!(captured["retry_revision"], revision);
    let from_trace = uuid::Uuid::parse_str(captured["trace_id"].as_str().unwrap()).unwrap();
    let failed = await_execution(app, alice, &flow, &captured["trace_id"]).await;
    assert_eq!(failed["status"], "error");
    assert!(failed["error"]
        .as_str()
        .unwrap()
        .contains("Batch expects an array"));

    let pin = state
        .executions
        .load_retry_revision(flow_id, owner, from_trace)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pin.revision, revision);
    assert!(!pin.graph.contains("Do not retain this label"));
    assert!(state
        .executions
        .load_retry_revision(flow_id, other, from_trace)
        .await
        .unwrap()
        .is_none());
    assert!(!failed.to_string().contains("graph"));
    let failed_id = failed["id"].as_str().unwrap();
    let (_, retained) = send(app, "GET", &history_path, Some(alice), None).await;
    assert_eq!(
        retained["previous_revision_retries"][failed_id],
        json!({"revision":revision,"status":"ready"})
    );
    assert!(!retained.to_string().contains("Pinned manual workflow"));
    let retry = retry_path(&failed);
    assert_eq!(
        send(app, "POST", &retry, Some(bob), Some(previous_mode.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // The current saved revision is now a successful (slow) run.
    save_canvas(
        app,
        alice,
        &flow,
        vec![json!({"id":"delay","data":{"type":"delay","config":{"delayMs":700}}})],
        vec![],
    )
    .await;
    let (_, edited) = send(app, "GET", &path, Some(alice), None).await;
    assert_ne!(edited["updated_at"], revision);
    let (status, current) = send(
        app,
        "POST",
        &retry,
        Some(alice),
        Some(json!({"mode":"current_saved"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{current}");
    let (_, active) = send(app, "GET", &history_path, Some(alice), None).await;
    assert_eq!(
        active["previous_revision_retries"][failed_id]["status"],
        "active_run"
    );
    assert_eq!(
        send(
            app,
            "POST",
            &retry,
            Some(alice),
            Some(previous_mode.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        await_execution(app, alice, &flow, &current["trace_id"]).await["status"],
        "completed"
    );

    let (status, pinned) = send(
        app,
        "POST",
        &retry,
        Some(alice),
        Some(previous_mode.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pinned}");
    assert_eq!(pinned["mode"], "previous_revision");
    assert_eq!(pinned["retry_of"], failed["id"]);
    assert_eq!(pinned["retry_revision"], revision);
    let result = await_execution(app, alice, &flow, &pinned["trace_id"]).await;
    assert_eq!(result["status"], "error");
    assert_eq!(result["error"], failed["error"]);
    assert_eq!(
        send(app, "GET", &path, Some(alice), None).await.1["canvas_nodes"],
        edited["canvas_nodes"]
    );

    for rejected in [
        json!({"type":"http-request","config":{"url":"https://never-visited.invalid","method":"POST"}}),
        json!({"type":"function","config":{"outputValue":"vault:test-retry-must-not-copy"}}),
        json!({"type":"function","config":{"outputValue":"synthetic private example"}}),
        json!({"type":"trigger","config":{}}),
    ] {
        save_canvas(
            app,
            alice,
            &flow,
            vec![json!({"id":"forbidden","data":rejected})],
            vec![],
        )
        .await;
        assert_eq!(
            send(app, "POST", &start_path, Some(alice), None).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    // Opt-out by default: no automatic input/graph capture, and no attempt
    // above invoked the rejected workflows.
    let history = send(app, "GET", &format!("{path}/executions"), Some(alice), None)
        .await
        .1;
    assert_eq!(history["executions"].as_array().unwrap().len(), 4);
}

async fn check_failed_run_retry(app: &Router, state: &AppState, alice: &str, bob: &str) {
    let flow = create_flow(
        app,
        alice,
        vec![json!({"id":"bad", "data":{"type":"nonexistent-test-node"}})],
        vec![],
    )
    .await;
    let (status, started) = deploy(app, alice, &flow).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let failed = await_execution(app, alice, &flow, &started["trace_id"]).await;
    assert_eq!(failed["status"], "error");
    assert_eq!(failed["no_trigger_payload"], true);

    let failed_id = failed["id"].as_str().unwrap();
    let path = format!("/api/v1/flows/{flow}/executions/{failed_id}/retry");
    let body = json!({"mode":"current_saved"});
    assert_eq!(
        send(app, "POST", &path, Some(bob), Some(body.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(send(app, "POST", &path, Some(alice), Some(json!({})))
        .await
        .0
        .is_client_error());

    save_canvas(
        app,
        alice,
        &flow,
        vec![json!({"id":"slow", "data":{"type":"delay","config":{"delayMs":500}}})],
        vec![],
    )
    .await;
    let (status, retried) = send(app, "POST", &path, Some(alice), Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["retry_of"], failed["id"]);
    assert_ne!(retried["trace_id"], started["trace_id"]);
    assert_eq!(
        send(app, "POST", &path, Some(alice), Some(body.clone()))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let completed = await_execution(app, alice, &flow, &retried["trace_id"]).await;
    assert_eq!(completed["status"], "completed");
    let success_path = format!(
        "/api/v1/flows/{flow}/executions/{}/retry",
        completed["id"].as_str().unwrap()
    );
    assert_eq!(
        send(app, "POST", &success_path, Some(alice), Some(body.clone()))
            .await
            .0,
        StatusCode::CONFLICT
    );

    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    let external = state
        .executions
        .record_start(flow_id, uuid::Uuid::now_v7(), false)
        .await
        .unwrap();
    state
        .executions
        .record_completion(external, "error", 0, Some("synthetic external failure"))
        .await
        .unwrap();
    let external_path = format!("/api/v1/flows/{flow}/executions/{external}/retry");
    assert_eq!(
        send(app, "POST", &external_path, Some(alice), Some(body.clone()))
            .await
            .0,
        StatusCode::CONFLICT
    );

    save_canvas(
        app,
        alice,
        &flow,
        vec![trigger("webhook", "/preview", json!({}))],
        vec![],
    )
    .await;
    assert_eq!(
        send(app, "POST", &path, Some(alice), Some(body)).await.0,
        StatusCode::CONFLICT
    );
}

async fn configure_errors(app: &Router, token: &str, flow: &str, config: Value) -> StatusCode {
    send(
        app,
        "PUT",
        &format!("/api/v1/flows/{flow}"),
        Some(token),
        Some(config),
    )
    .await
    .0
}

async fn check_webhook_error_workflow(app: &Router, state: &AppState, alice: &str, bob: &str) {
    use z8run_core::engine::EngineEvent;

    let debug = || json!({"id":"debug", "data":{"type":"debug"}});
    let bad = || json!({"id":"bad", "data":{"type":"bad-test-error-node"}});
    let sink = create_flow(app, alice, vec![debug()], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &sink, json!({"accepts_flow_errors":true})).await,
        StatusCode::OK
    );
    let foreign = create_flow(app, bob, vec![debug()], vec![]).await;
    assert_eq!(
        configure_errors(app, bob, &foreign, json!({"accepts_flow_errors":true})).await,
        StatusCode::OK
    );
    let source = create_flow(
        app,
        alice,
        vec![trigger("in", "/errors", json!({})), bad()],
        vec![edge("in", "bad")],
    )
    .await;
    assert_eq!(
        configure_errors(app, alice, &source, json!({"error_handler_id":foreign})).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        configure_errors(app, alice, &source, json!({"error_handler_id":source})).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        configure_errors(app, alice, &source, json!({"error_handler_id":sink})).await,
        StatusCode::OK
    );
    assert_eq!(deploy(app, alice, &source).await.0, StatusCode::OK);

    // A manual failure with an otherwise valid link must not run the sink.
    let manual = create_flow(app, alice, vec![bad()], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &manual, json!({"error_handler_id":sink})).await,
        StatusCode::OK
    );
    let original = deploy(app, alice, &manual).await.1;
    assert_eq!(
        await_execution(app, alice, &manual, &original["trace_id"]).await["status"],
        "error"
    );
    let sink_id = uuid::Uuid::parse_str(&sink).unwrap();
    assert!(state
        .executions
        .get_history(sink_id, 50)
        .await
        .unwrap()
        .is_empty());

    // Edit the source link without republishing. The deployed webhook retains the old link.
    assert_eq!(
        configure_errors(app, alice, &source, json!({"error_handler_id":null})).await,
        StatusCode::OK
    );
    let mut events = state.engine.subscribe_events();
    let (status, _) = send(
        app,
        "POST",
        &format!("/hook/{source}/errors"),
        None,
        Some(json!({"secret":"never-pass-this"})),
    )
    .await;
    assert!(status.is_server_error());
    let received = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let EngineEvent::NodeCompleted {
                flow_id,
                output_preview,
                ..
            } = events.recv().await.unwrap()
            {
                if flow_id == sink_id {
                    break output_preview.expect("handler output");
                }
            }
        }
    })
    .await
    .expect("webhook error did not dispatch the opted-in handler");
    assert_eq!(received["event"], "workflow_failed");
    assert_eq!(received["code"], "execution_failed");
    assert_eq!(received["flow_id"], source);
    assert_eq!(received.as_object().unwrap().len(), 5);
    let source_rows = state
        .executions
        .get_history(uuid::Uuid::parse_str(&source).unwrap(), 50)
        .await
        .unwrap();
    assert_eq!(source_rows[0].status, "error");
    assert_eq!(received["execution_id"], source_rows[0].id.to_string());
    assert_eq!(received["trace_id"], source_rows[0].trace_id.to_string());
    // Node events can arrive before the asynchronous history recorder commits.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while state
            .executions
            .get_history(sink_id, 1)
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("handler execution was not recorded");
    assert_eq!(
        state
            .executions
            .get_history(sink_id, 50)
            .await
            .unwrap()
            .len(),
        1
    );

    let success = create_flow(
        app,
        alice,
        vec![trigger("in", "/ok", json!({})), http_out("out", 201)],
        vec![edge("in", "out")],
    )
    .await;
    assert_eq!(
        configure_errors(app, alice, &success, json!({"error_handler_id":sink})).await,
        StatusCode::OK
    );
    assert_eq!(deploy(app, alice, &success).await.0, StatusCode::OK);
    assert_eq!(hook(app, &success, "/ok", None).await, StatusCode::CREATED);
    assert_eq!(
        state
            .executions
            .get_history(sink_id, 50)
            .await
            .unwrap()
            .len(),
        1
    );

    // Failure of a handler must not start its own configured error workflow.
    let next = create_flow(app, alice, vec![debug()], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &next, json!({"accepts_flow_errors":true})).await,
        StatusCode::OK
    );
    save_canvas(app, alice, &sink, vec![bad()], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &sink, json!({"error_handler_id":next})).await,
        StatusCode::OK
    );
    assert!(hook(app, &source, "/errors", None).await.is_server_error());
    // The hook returns immediately on failure, before the background recorder
    // necessarily finishes dispatching and recording the handler run.
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let rows = state.executions.get_history(sink_id, 50).await.unwrap();
            if rows.len() == 2 && rows[0].status == "error" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("second handler execution was not recorded as error");
    assert!(state
        .executions
        .get_history(uuid::Uuid::parse_str(&next).unwrap(), 50)
        .await
        .unwrap()
        .is_empty());

    // Revocation takes effect even for already published source workflows.
    assert_eq!(
        configure_errors(app, alice, &sink, json!({"accepts_flow_errors":false})).await,
        StatusCode::OK
    );
    assert!(hook(app, &source, "/errors", None).await.is_server_error());
    assert_eq!(
        state
            .executions
            .get_history(sink_id, 50)
            .await
            .unwrap()
            .len(),
        2
    );
}

/// Exercise the real LLM node and published HTTP workflow against a local
/// provider. A quota response may only reach an explicitly wired error branch.
async fn check_llm_error_routing(app: &Router, state: &AppState, owner: &str) {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let requests = Arc::new(AtomicUsize::new(0));
    let received = requests.clone();
    let mock = Router::new().route(
        "/{scenario}/chat/completions",
        axum::routing::post(
            move |axum::extract::Path(scenario): axum::extract::Path<String>,
                  axum::Json(body): axum::Json<Value>| {
                let received = received.clone();
                async move {
                    received.fetch_add(1, Ordering::SeqCst);
                    if scenario == "rate-limited" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"error": "synthetic provider detail"})),
                        )
                            .into_response();
                    }
                    if body["stream"] == true {
                        (
                            [("content-type", "text/event-stream")],
                            concat!(
                                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Xin chào\"},\"finish_reason\":null}]}\n\n",
                                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                                "data: [DONE]\n\n"
                            ),
                        )
                            .into_response()
                    } else {
                        axum::Json(json!({"choices":[{"message":{"content":"Xin chào"},
                            "finish_reason":"stop"}]}))
                        .into_response()
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local model");
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    for (scenario, response_edge, error_edge, expected_status, execution_status) in [
        (
            "rate-limited",
            true,
            false,
            StatusCode::INTERNAL_SERVER_ERROR,
            "error",
        ),
        (
            "rate-limited",
            true,
            true,
            StatusCode::BAD_GATEWAY,
            "completed",
        ),
        (
            "rate-limited",
            false,
            true,
            StatusCode::BAD_GATEWAY,
            "completed",
        ),
        ("ok", true, true, StatusCode::OK, "completed"),
    ] {
        let mut nodes = vec![
            trigger("hook", "/ai", json!({})),
            json!({"id":"llm", "data":{"type":"llm", "outputs":[
                {"id":"response","type":"object"},{"id":"error","type":"any"}
            ], "config":{
                "provider":"openai", "model":"local-lint-test",
                "apiKey":uuid::Uuid::new_v4().to_string(),
                "baseUrl":format!("http://{address}/{scenario}")
            }}}),
        ];
        let mut edges = vec![edge("hook", "llm")];
        if response_edge {
            nodes.push(http_out("success", 200));
            edges.push(json!({"source":"llm","target":"success","sourceHandle":"response"}));
        }
        if error_edge {
            nodes.push(http_out("failure", 502));
            edges.push(json!({"source":"llm","target":"failure","sourceHandle":"error"}));
        }
        let flow = create_flow(app, owner, nodes, edges).await;
        assert_eq!(deploy(app, owner, &flow).await.0, StatusCode::OK);

        let mut events = state.engine.subscribe_events();
        let previous = requests.load(Ordering::SeqCst);
        let (status, body) = send(
            app,
            "POST",
            &format!("/hook/{flow}/ai"),
            None,
            Some(json!("Synthetic test")),
        )
        .await;
        assert_eq!(requests.load(Ordering::SeqCst), previous + 1);
        assert_eq!(status, expected_status, "{scenario}: {body}");
        match expected_status {
            StatusCode::OK => assert_eq!(body["text"], "Xin chào"),
            StatusCode::INTERNAL_SERVER_ERROR => {
                assert_eq!(body, json!({"error":"Flow execution failed"}));
            }
            _ => assert!(body["error"].is_string(), "{body}"),
        }
        let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
        let trace = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let z8run_core::engine::EngineEvent::FlowStarted {
                    flow_id: observed,
                    trace_id,
                    ..
                } = events.recv().await.unwrap()
                {
                    if observed == flow_id {
                        break trace_id;
                    }
                }
            }
        })
        .await
        .expect("hook execution did not start");
        let record = await_execution(app, owner, &flow, &json!(trace)).await;
        assert_eq!(record["status"], execution_status);
        assert!(!record.to_string().contains("synthetic provider detail"));
    }

    server.abort();
}

async fn check_manual_subflows(app: &Router, state: &AppState, alice: &str, bob: &str) {
    use z8run_core::engine::EngineEvent;
    let ordinary =
        |id: &str, kind: &str, config: Value| json!({"id":id,"data":{"type":kind,"config":config}});
    let call = |id: &str, target: &str| ordinary(id, "subflow", json!({"workflow_id":target}));
    let leaf = create_flow(
        app,
        alice,
        vec![ordinary(
            "copy",
            "function",
            json!({"template":{"copied":"{from_parent}"}}),
        )],
        vec![],
    )
    .await;
    let wrapper = create_flow(app, alice, vec![call("nested", &leaf)], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &wrapper, json!({"accepts_subflow_calls":true})).await,
        StatusCode::OK
    );
    let parent = create_flow(
        app,
        alice,
        vec![
            ordinary("seed", "function", json!({"outputValue":{"from_parent":7}})),
            call("left", &wrapper),
            call("right", &wrapper),
            ordinary("out1", "debug", json!({})),
            ordinary("out2", "debug", json!({})),
        ],
        vec![
            edge("seed", "left"),
            edge("seed", "right"),
            edge("left", "out1"),
            edge("right", "out2"),
        ],
    )
    .await;

    assert_eq!(deploy(app, alice, &parent).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        configure_errors(app, alice, &leaf, json!({"accepts_subflow_calls":true})).await,
        StatusCode::OK
    );
    let foreign = create_flow(app, bob, vec![call("foreign", &wrapper)], vec![]).await;
    assert_eq!(deploy(app, bob, &foreign).await.0, StatusCode::NOT_FOUND);

    let mut events = state.engine.subscribe_events();
    let (status, started) = deploy(app, alice, &parent).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let ids = started["node_map"].as_object().unwrap();
    assert_ne!(ids["left"], ids["right"]);
    let outputs = [ids["out1"].as_str().unwrap(), ids["out2"].as_str().unwrap()];
    let outputs = outputs.map(|id| uuid::Uuid::parse_str(id).unwrap());
    let parent_id = uuid::Uuid::parse_str(&parent).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut found = std::collections::HashSet::new();
        while found.len() < outputs.len() {
            if let EngineEvent::NodeCompleted {
                flow_id,
                node_id,
                output_preview,
                ..
            } = events.recv().await.unwrap()
            {
                if flow_id == parent_id && outputs.contains(&node_id) {
                    assert_eq!(output_preview, Some(json!({"copied":7})));
                    found.insert(node_id);
                }
            }
        }
    })
    .await
    .expect("Both callers must forward the child result");
    assert_eq!(
        await_execution(app, alice, &parent, &started["trace_id"]).await["status"],
        "completed"
    );
    assert!(state
        .executions
        .get_history(uuid::Uuid::parse_str(&leaf).unwrap(), 50)
        .await
        .unwrap()
        .is_empty());

    // A callable child cannot also act as a webhook or create a recursive call graph.
    let public = create_flow(
        app,
        alice,
        vec![trigger("in", "/call", json!({})), call("child", &leaf)],
        vec![edge("in", "child")],
    )
    .await;
    assert_eq!(deploy(app, alice, &public).await.0, StatusCode::OK);
    let caller = create_flow(app, alice, vec![call("cannot-call-hook", &public)], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &public, json!({"accepts_subflow_calls":true})).await,
        StatusCode::OK
    );
    assert_eq!(deploy(app, alice, &caller).await.0, StatusCode::BAD_REQUEST);
    save_canvas(app, alice, &leaf, vec![call("loop", &wrapper)], vec![]).await;
    let (status, body) = deploy(app, alice, &parent).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Recursive"));
}

async fn check_google_calendar_import_requires_vault(app: &Router, alice: &str, bob: &str) {
    let node = |token: &str| {
        json!({"id":"calendar","data":{
            "type":"google-calendar",
            "config":{"calendarId":"primary","timeMin":"2026-12-20T00:00:00Z",
                "timeMax":"2026-12-21T00:00:00Z","pageSize":10,"token":token}
        }})
    };
    let import = |token: &str| {
        json!({
            "export_format":1,
            "flow":{"name":"Calendar import","canvas_nodes":[node(token)],"canvas_edges":[]}
        })
    };
    let path = "/api/v1/flows/import";
    let (status, denied) = send(
        app,
        "POST",
        path,
        Some(alice),
        Some(import("fixture-inline-token")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!denied.to_string().contains("fixture-inline-token"));

    let (status, imported) = send(
        app,
        "POST",
        path,
        Some(alice),
        Some(import("vault:calendar-key-not-present")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{imported}");
    let id = imported["id"].as_str().unwrap();
    let path = format!("/api/v1/flows/{id}");
    let (status, canvas) = send(app, "GET", &path, Some(alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        canvas["canvas_nodes"][0],
        node("vault:calendar-key-not-present")
    );
    assert_eq!(
        send(app, "GET", &path, Some(bob), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(
            app,
            "PUT",
            &path,
            Some(alice),
            Some(json!({
                "canvas_nodes":[node("fixture-inline-token")]
            }))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    // No provider request: this deliberately absent Vault key must fail at
    // node configuration/validation before any connection is opened.
    let (status, started) = deploy(app, alice, id).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let execution = await_execution(app, alice, id, &started["trace_id"]).await;
    assert_eq!(execution["status"], "error");
    assert!(execution["error"]
        .as_str()
        .unwrap()
        .contains("Vault OAuth access token"));
}

async fn check_published_subflows(app: &Router, state: &AppState, alice: &str, bob: &str) {
    let leaf_node = |version: &str| {
        json!({"id":"copy","data":{
            "type":"function","config":{"template":{"copied":"{body.item}","version":version}}
        }})
    };
    let call = |target: &str| {
        json!({"id":"child","data":{
            "type":"subflow","config":{"workflow_id":target}
        }})
    };
    let leaf = create_flow(app, alice, vec![leaf_node("old")], vec![]).await;
    let wrapper = create_flow(app, alice, vec![call(&leaf)], vec![]).await;
    for id in [&leaf, &wrapper] {
        assert_eq!(
            configure_errors(app, alice, id, json!({"accepts_subflow_calls":true})).await,
            StatusCode::OK
        );
    }
    let canvas = |target: &str| {
        vec![
            trigger(
                "in",
                "/call",
                json!({"authType":"bearer","authToken":"webhook-test-only"}),
            ),
            call(target),
            http_out("respond", 201),
        ]
    };
    let edges = || vec![edge("in", "child"), edge("child", "respond")];
    let parent = create_flow(app, alice, canvas(&wrapper), edges()).await;
    let foreign = create_flow(app, bob, canvas(&wrapper), edges()).await;
    assert_eq!(deploy(app, bob, &foreign).await.0, StatusCode::NOT_FOUND);
    let denied = create_flow(app, alice, vec![http_out("child-response", 202)], vec![]).await;
    assert_eq!(
        configure_errors(app, alice, &denied, json!({"accepts_subflow_calls":true})).await,
        StatusCode::OK
    );
    let bad_parent = create_flow(app, alice, canvas(&denied), edges()).await;
    assert_eq!(
        deploy(app, alice, &bad_parent).await.0,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(deploy(app, alice, &parent).await.0, StatusCode::OK);
    let path = format!("/hook/{parent}/call");
    assert_eq!(
        hook(app, &parent, "/call", None).await,
        StatusCode::UNAUTHORIZED
    );
    let invoke = || {
        send(
            app,
            "POST",
            &path,
            Some("webhook-test-only"),
            Some(json!({"item":"from-hook"})),
        )
    };
    assert_eq!(
        invoke().await,
        (
            StatusCode::CREATED,
            json!({"copied":"from-hook","version":"old"})
        )
    );

    save_canvas(app, alice, &leaf, vec![leaf_node("new")], vec![]).await;
    assert_eq!(
        invoke().await,
        (
            StatusCode::CREATED,
            json!({"copied":"from-hook","version":"old"})
        )
    );
    assert_eq!(deploy(app, alice, &parent).await.0, StatusCode::OK);
    assert_eq!(
        invoke().await,
        (
            StatusCode::CREATED,
            json!({"copied":"from-hook","version":"new"})
        )
    );

    // Existing deployments honor revocation without importing a new child draft.
    assert_eq!(
        configure_errors(app, alice, &leaf, json!({"accepts_subflow_calls":false})).await,
        StatusCode::OK
    );
    assert_eq!(invoke().await.0, StatusCode::BAD_REQUEST);
    assert!(state
        .executions
        .get_history(uuid::Uuid::parse_str(&leaf).unwrap(), 50)
        .await
        .unwrap()
        .is_empty());
}

async fn check_draft_preview_is_read_only(app: &Router, state: &AppState, alice: &str, bob: &str) {
    let flow = create_flow(app, alice, vec![
        json!({"id":"old","data":{"type":"http-request","label":"Existing node","config":{"auth":{"token":"private-fixture"}}}}),
        json!({"id":"same-id","data":{"type":"function","label":"Existing","config":{}}}),
    ], vec![edge("old","same-id")]).await;
    let base_path = format!("/api/v1/flows/{flow}");
    let (_, stored) = send(app, "GET", &base_path, Some(alice), None).await;
    let path = format!("{base_path}/drafts/preview");
    let draft = json!({
        "base_updated_at":stored["updated_at"],
        "nodes":[
            {"id":"same-id","label":"Changed title","operation":{"kind":"literal","value":{"x":7}}},
            {"id":"leaf","label":"Read x","operation":{"kind":"extract","path":"x"}}
        ],
        "edges":[{"source":"same-id","target":"leaf"}]
    });
    assert_eq!(
        send(app, "POST", &path, Some(bob), Some(draft.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (status, preview) = send(app, "POST", &path, Some(alice), Some(draft.clone())).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["requires_review"], true);
    assert_eq!(
        preview["changes"],
        json!({
            "added_nodes":["leaf"], "updated_nodes":["same-id"], "removed_nodes":["old"],
            "added_edges":1, "removed_edges":1
        })
    );
    assert!(!preview.to_string().contains("private-fixture"));
    assert_eq!(
        preview["canvas_nodes"][0]["data"]["config"]["outputValue"]["x"],
        7
    );
    let (_, unchanged) = send(app, "GET", &base_path, Some(alice), None).await;
    assert_eq!(unchanged["updated_at"], stored["updated_at"]);
    assert_eq!(unchanged["canvas_nodes"], stored["canvas_nodes"]);
    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    assert!(state
        .executions
        .get_history(flow_id, 50)
        .await
        .unwrap()
        .is_empty());

    for edges in [
        json!([{"source":"same-id","target":"leaf"},{"source":"leaf","target":"same-id"}]),
        json!([{"source":"same-id","target":"missing"}]),
        json!([{"source":"same-id","target":"leaf"},{"source":"same-id","target":"leaf"}]),
    ] {
        let mut rejected = draft.clone();
        rejected["edges"] = edges;
        assert_eq!(
            send(app, "POST", &path, Some(alice), Some(rejected))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut network = draft.clone();
    network["nodes"][0]["operation"] = json!({"kind":"http_request","url":"https://example.test"});
    assert_eq!(
        send(app, "POST", &path, Some(alice), Some(network)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut vault = draft.clone();
    vault["nodes"][0]["operation"]["value"] = json!({"bad":["vault:do-not-resolve"]});
    assert_eq!(
        send(app, "POST", &path, Some(alice), Some(vault)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "PUT",
            &base_path,
            Some(alice),
            Some(json!({"name":"edited after draft"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        send(app, "POST", &path, Some(alice), Some(draft)).await.0,
        StatusCode::CONFLICT
    );
}

async fn check_account_ai_settings(app: &Router, model: &ScriptedModel, alice: &str, bob: &str) {
    let path = "/api/v1/settings/ai";
    let probe = "/api/v1/settings/ai/test";
    let put = |provider: &str, name: &str, key: &str| json!({"provider":provider,"model":name,"api_key":key});
    let get =
        |provider: &str, name: &str| json!({"configured":true,"provider":provider,"model":name});
    assert_eq!(
        send(app, "GET", path, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(app, "GET", path, Some(alice), None).await.1,
        json!({"configured":false})
    );
    assert_eq!(
        send(app, "POST", probe, Some(alice), Some(json!({})))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let flow = create_flow(app, bob, vec![], vec![]).await;
    let flow_path = format!("/api/v1/flows/{flow}");
    let (_, stored) = send(app, "GET", &flow_path, Some(bob), None).await;
    let draft_request = json!({
        "base_updated_at": stored["updated_at"],
        "instruction": "synthetic prompt",
        "intent": "create",
        "allow_model_request": true,
    });
    let generation = format!("{flow_path}/drafts/generate");
    assert_eq!(
        send(
            app,
            "POST",
            &generation,
            Some(bob),
            Some(draft_request.clone())
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert!(
        model.calls.lock().unwrap().is_empty(),
        "no shared model fallback"
    );

    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(alice),
            Some(put("openai", "fixture-alice", "fixture-ALICE"))
        )
        .await,
        (StatusCode::OK, get("openai", "fixture-alice"))
    );
    assert_eq!(
        send(app, "GET", path, Some(bob), None).await.1,
        json!({"configured":false})
    );
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(bob),
            Some(put("deepseek", "fixture-bob", " "))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(bob),
            Some(put("deepseek", "fixture-bob", "fixture-BOB"))
        )
        .await,
        (StatusCode::OK, get("deepseek", "fixture-bob"))
    );
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(alice),
            Some(json!({"provider":"groq","model":"changed"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(alice),
            Some(json!({"provider":"openai","model":"fixture-alice-v2","url":"http://127.0.0.1/"}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(alice),
            Some(json!({"provider":"openai","model":"fixture-alice-v2"}))
        )
        .await,
        (StatusCode::OK, get("openai", "fixture-alice-v2"))
    );
    assert_eq!(
        send(app, "GET", path, Some(bob), None).await.1,
        get("deepseek", "fixture-bob")
    );
    assert_eq!(
        send(app, "POST", probe, Some(bob), None).await.0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    model.push(
        json!({"nodes":[{"id":"probe","label":"Probe","operation":{"kind":"pass"}}],"edges":[]}),
    );
    assert_eq!(
        send(app, "POST", probe, Some(bob), Some(json!({}))).await,
        (StatusCode::OK, json!({"ok":true}))
    );
    assert!(model.calls.lock().unwrap()[0].1.is_none());
    model.calls.lock().unwrap().clear();
    assert_eq!(
        send(app, "DELETE", path, Some(bob), None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(app, "GET", path, Some(bob), None).await.1,
        json!({"configured":false})
    );
    assert_eq!(
        send(app, "GET", path, Some(alice), None).await.1,
        get("openai", "fixture-alice-v2")
    );
    assert_eq!(
        send(app, "POST", &generation, Some(bob), Some(draft_request))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert!(model.calls.lock().unwrap().is_empty());
    // Restore Bob's own profile for concurrent generation coverage below.
    assert_eq!(
        send(
            app,
            "PUT",
            path,
            Some(bob),
            Some(put("deepseek", "fixture-bob", "fixture-BOB"))
        )
        .await
        .0,
        StatusCode::OK
    );
}

async fn check_model_drafts(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    alice: &str,
    bob: &str,
) {
    let flow = create_flow(app, alice, vec![
        json!({"id":"private-id","data":{"type":"function","label":"Old private label","config":{"outputValue":"Private literal"}}}),
    ], vec![]).await;
    let base_path = format!("/api/v1/flows/{flow}");
    let (_, original) = send(app, "GET", &base_path, Some(alice), None).await;
    let endpoint = format!("{base_path}/drafts/generate");
    let request = json!({
        "base_updated_at":original["updated_at"],
        "instruction":"Make a constant output",
        "intent":"create",
        "allow_model_request":true
    });
    let mut denied = request.clone();
    denied["allow_model_request"] = false.into();
    assert_eq!(
        send(app, "POST", &endpoint, Some(alice), Some(denied))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(app, "POST", &endpoint, Some(bob), Some(request.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(model.calls.lock().unwrap().is_empty());

    let draft = json!({"nodes":[{"id":"new","label":"Constant","operation":{"kind":"literal","value":7}}],"edges":[]});
    model.push(draft.clone());
    let (status, preview) = send(app, "POST", &endpoint, Some(alice), Some(request.clone())).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["canvas_nodes"][0]["data"]["config"]["outputValue"],
        7
    );
    assert_eq!(
        model.calls.lock().unwrap()[0],
        ("Make a constant output".into(), None)
    );
    assert_eq!(preview["requires_review"], true);

    let mut repair = request.clone();
    repair["intent"] = "repair".into();
    model.push(json!({"nodes":[
        {"id":"n1","label":"ignored for keep","operation":{"kind":"keep"}},
        {"id":"new-tail","label":"Pass result","operation":{"kind":"pass"}}
    ],"edges":[{"source":"n1","target":"new-tail"}]}));
    let (status, preview) = send(app, "POST", &endpoint, Some(alice), Some(repair)).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        model.calls.lock().unwrap()[1].1,
        Some(json!({"nodes":[{"id":"n1","kind":"literal"}],"edges":[]}))
    );
    assert_eq!(preview["canvas_nodes"][0]["id"], "private-id");
    assert_eq!(
        preview["canvas_nodes"][0]["data"]["config"]["outputValue"],
        "Private literal"
    );
    assert_eq!(preview["canvas_edges"][0]["source"], "private-id");

    model.push(json!({"nodes":[{"id":"x","label":"No HTTP","operation":{"kind":"http_request"}}],"edges":[]}));
    assert_eq!(
        send(app, "POST", &endpoint, Some(alice), Some(request.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(app, "GET", &base_path, Some(alice), None).await.1["canvas_nodes"],
        original["canvas_nodes"]
    );
    assert!(state
        .executions
        .get_history(uuid::Uuid::parse_str(&flow).unwrap(), 50)
        .await
        .unwrap()
        .is_empty());

    model.push(draft);
    model.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let response = async {
        send(app, "POST", &endpoint, Some(alice), Some(request))
            .await
            .0
    };
    let edit = async {
        model.entered.notified().await;
        assert_eq!(
            send(
                app,
                "PUT",
                &base_path,
                Some(alice),
                Some(json!({"name":"Edited during generation"}))
            )
            .await
            .0,
            StatusCode::OK
        );
        model.resume.notify_one();
    };
    let (status, _) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(response, edit)
    })
    .await
    .unwrap();
    assert_eq!(status, StatusCode::CONFLICT);
}

async fn check_busy_model_admission(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    alice: &str,
    bob: &str,
) {
    let a = create_flow(app, alice, vec![], vec![]).await;
    let b = create_flow(app, bob, vec![], vec![]).await;
    let a_path = format!("/api/v1/flows/{a}");
    let b_path = format!("/api/v1/flows/{b}");
    let (_, a_before) = send(app, "GET", &a_path, Some(alice), None).await;
    let (_, b_before) = send(app, "GET", &b_path, Some(bob), None).await;
    let a_generate = format!("{a_path}/drafts/generate");
    let b_generate = format!("{b_path}/drafts/generate");
    let input = |before: &Value, instruction: &str| {
        json!({"base_updated_at":before["updated_at"],"intent":"create",
            "instruction":instruction,"allow_model_request":true})
    };
    let a_input = input(&a_before, "first synthetic owner");
    let b_input = input(&b_before, "second synthetic owner");
    let draft = json!({"nodes":[{"id":"test","label":"Constant","operation":{"kind":"literal","value":7}}],"edges":[]});
    let before_count = model.calls.lock().unwrap().len();
    model.push(draft.clone());
    model.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let first = send(app, "POST", &a_generate, Some(alice), Some(a_input));
    let contest = async {
        model.entered.notified().await;
        // The first request is still blocked in the model. The second owner
        // must receive a response without making any second model call or
        // waiting for the first request's permit.
        let (status, busy) = send(app, "POST", &b_generate, Some(bob), Some(b_input.clone())).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{busy}");
        assert!(busy["error"]["message"].as_str().unwrap().contains("busy"));
        assert_eq!(model.calls.lock().unwrap().len(), before_count + 1);
        model.resume.notify_one();
    };
    let ((status, preview), ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(first, contest)
    })
    .await
    .expect("busy caller must not queue behind a held permit");
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["requires_review"], true);

    model.push(draft);
    let (status, recovered) = send(app, "POST", &b_generate, Some(bob), Some(b_input)).await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered["requires_review"], true);
    assert_eq!(model.calls.lock().unwrap().len(), before_count + 2);

    for (id, path, owner, previous) in [(a, a_path, alice, a_before), (b, b_path, bob, b_before)] {
        let (_, unchanged) = send(app, "GET", &path, Some(owner), None).await;
        assert_eq!(unchanged["updated_at"], previous["updated_at"]);
        assert_eq!(unchanged["canvas_nodes"], previous["canvas_nodes"]);
        assert_eq!(unchanged["deployed"], false);
        let id = uuid::Uuid::parse_str(&id).unwrap();
        assert!(state
            .executions
            .get_history(id, 50)
            .await
            .unwrap()
            .is_empty());
    }
}

async fn check_ai_field_mapping_execution(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    alice: &str,
) {
    use z8run_core::engine::EngineEvent;
    let flow = create_flow(app, alice, vec![], vec![]).await;
    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    let base = format!("/api/v1/flows/{flow}");
    let review_path = format!("{base}/drafts/generate");
    let apply_path = format!("{base}/drafts/apply");
    let request_model = |saved: Value, intent: &str| {
        json!({
            "base_updated_at":saved["updated_at"], "intent":intent,
            "instruction":"Select public customer fields from a sample; use short keys",
            "allow_model_request":true,
        })
    };
    let (_, empty) = send(app, "GET", &base, Some(alice), None).await;
    let source = json!({"id":"source","label":"Sample","operation":{"kind":"literal",
        "value":{"customer":{"display":"An","id":9,"internal":"do-not-include"},"other":"discard"}}});
    let mapper = |mappings: Value| {
        json!({
            "id":"select","label":"Field mapping","operation":{"kind":"map_fields","mappings":mappings}
        })
    };
    let draft = |mapping: Value| {
        json!({
            "nodes":[source.clone(),mapper(mapping)],
            "edges":[{"source":"source","target":"select"}],
        })
    };
    for rejected in [
        json!([{"from":"customer","to":"customer"},{"from":"customer.id","to":"id"}]),
        json!([{"from":"customer.id","to":"key"},{"from":"customer.display","to":"key"}]),
        json!([{"from":"customer.id","to":"__proto__"}]),
        json!([{"from":"customer.id","to":"nested.id"}]),
        json!([{"from":"customer.id","to":"id","default":"vault:fixture"}]),
        json!([{"from":"items.00","to":"id"}]),
    ] {
        model.push(draft(rejected));
        assert_eq!(
            send(
                app,
                "POST",
                &review_path,
                Some(alice),
                Some(request_model(empty.clone(), "create"))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    model.push(draft(json!([
        {"from":"customer.display","to":"name"},
        {"from":"customer.id","to":"id"},
        {"from":"customer.missing","to":"missing"},
    ])));
    let (status, preview) = send(
        app,
        "POST",
        &review_path,
        Some(alice),
        Some(request_model(empty, "create")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["canvas_nodes"][1]["data"]["type"], "mapper");
    let approve = |preview: Value, confirmed: bool| {
        json!({
            "review_id":preview["review_id"], "proposal":preview["proposal"], "confirmed":confirmed
        })
    };
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(alice),
            Some(approve(preview.clone(), false))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(alice),
            Some(approve(preview, true))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(state
        .executions
        .get_history(flow_id, 50)
        .await
        .unwrap()
        .is_empty());

    let run = |expected: Value, end_node: &'static str| {
        let mut events = state.engine.subscribe_events();
        let flow = &flow;
        async move {
            let (status, started) = deploy(app, alice, flow).await;
            assert_eq!(status, StatusCode::OK, "{started}");
            let end =
                uuid::Uuid::parse_str(started["node_map"][end_node].as_str().unwrap()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if let EngineEvent::NodeCompleted {
                        flow_id: recorded_flow,
                        node_id,
                        output_preview,
                        ..
                    } = events.recv().await.unwrap()
                    {
                        if recorded_flow == flow_id && node_id == end {
                            assert_eq!(output_preview, Some(expected));
                            break;
                        }
                    }
                }
            })
            .await
            .expect("Reviewed flow must produce an actual engine result");
            assert_eq!(
                await_execution(app, alice, flow, &started["trace_id"]).await["status"],
                "completed"
            );
        }
    };
    run(json!({"name":"An","id":9}), "select").await;

    let (_, saved) = send(app, "GET", &base, Some(alice), None).await;
    model.push(json!({"nodes":[
        {"id":"n1","label":"ignored","operation":{"kind":"keep"}},
        {"id":"n2","label":"ignored","operation":{"kind":"keep"}},
        {"id":"new-tail","label":"Only the name","operation":{"kind":"extract","path":"name"}}
    ],"edges":[{"source":"n1","target":"n2"},{"source":"n2","target":"new-tail"}]}));
    let (status, repaired) = send(
        app,
        "POST",
        &review_path,
        Some(alice),
        Some(request_model(saved, "repair")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repaired}");
    assert_eq!(
        model.calls.lock().unwrap().last().unwrap().1,
        Some(
            json!({"nodes":[{"id":"n1","kind":"literal"},{"id":"n2","kind":"map_fields"}],
            "edges":[{"source":"n1","target":"n2"}]})
        )
    );
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(alice),
            Some(approve(repaired, true))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        state
            .executions
            .get_history(flow_id, 50)
            .await
            .unwrap()
            .len(),
        1
    );
    run(json!("An"), "new-tail").await;
}

async fn check_ai_json_text_round_trip(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    owner: &str,
) {
    use z8run_core::engine::EngineEvent;
    let flow = create_flow(app, owner, vec![], vec![]).await;
    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    let path = format!("/api/v1/flows/{flow}");
    let generate_path = format!("{path}/drafts/generate");
    let apply_path = format!("{path}/drafts/apply");
    let generate = |saved: Value, intent: &str| {
        json!({
            "base_updated_at": saved["updated_at"], "intent": intent, "allow_model_request": true,
            "instruction":"Read the built-in triggered flag, encode it as JSON text, then decode it",
        })
    };
    let (status, old) = send(app, "GET", &path, Some(owner), None).await;
    assert_eq!(status, StatusCode::OK);
    let proposed = json!({"nodes":[
        {"id":"read","label":"Read triggered","operation":{"kind":"extract","path":"triggered"}},
        {"id":"encode","label":"Encode JSON","operation":{"kind":"stringify_json"}},
        {"id":"decode","label":"Decode JSON","operation":{"kind":"parse_json"}}
    ], "edges":[{"source":"read","target":"encode"},{"source":"encode","target":"decode"}]});
    let mut invalid = proposed.clone();
    invalid["nodes"][2]["operation"]["code"] = "not allowed".into();
    model.push(invalid);
    assert_eq!(
        send(
            app,
            "POST",
            &generate_path,
            Some(owner),
            Some(generate(old.clone(), "create"))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
    );
    model.push(proposed);
    let (status, draft) = send(
        app,
        "POST",
        &generate_path,
        Some(owner),
        Some(generate(old, "create")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{draft}");
    assert_eq!(
        draft["canvas_nodes"][1]["data"]["config"],
        json!({"action":"stringify"})
    );
    assert_eq!(
        draft["canvas_nodes"][2]["data"]["config"],
        json!({"action":"parse"})
    );
    let approve = |draft: Value, confirmed: bool| {
        json!({
            "confirmed":confirmed, "review_id":draft["review_id"], "proposal":draft["proposal"],
        })
    };
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(owner),
            Some(approve(draft.clone(), false))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST,
    );
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(owner),
            Some(approve(draft, true))
        )
        .await
        .0,
        StatusCode::OK,
    );
    assert!(state
        .executions
        .get_history(flow_id, 50)
        .await
        .unwrap()
        .is_empty());

    let run = |output: &'static str, expected: Value| {
        let mut events = state.engine.subscribe_events();
        let flow = &flow;
        async move {
            let (status, started) = deploy(app, owner, flow).await;
            assert_eq!(status, StatusCode::OK, "{started}");
            let id = uuid::Uuid::parse_str(started["node_map"][output].as_str().unwrap()).unwrap();
            let trace = uuid::Uuid::parse_str(started["trace_id"].as_str().unwrap()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                let mut observed = None;
                loop {
                    match events.recv().await.unwrap() {
                        EngineEvent::NodeCompleted {
                            flow_id: work,
                            node_id,
                            output_preview,
                            ..
                        } if work == flow_id && node_id == id => observed = output_preview,
                        EngineEvent::FlowCompleted { trace_id, .. } if trace_id == trace => {
                            assert_eq!(observed, Some(expected));
                            break;
                        }
                        EngineEvent::FlowError {
                            trace_id, error, ..
                        } if trace_id == trace => panic!("{error}"),
                        _ => {}
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(
                await_execution(app, owner, flow, &started["trace_id"]).await["status"],
                "completed"
            );
        }
    };
    run("decode", json!(true)).await;

    let (_, saved) = send(app, "GET", &path, Some(owner), None).await;
    model.push(json!({"nodes":[
        {"id":"n1","label":"ignored","operation":{"kind":"keep"}},
        {"id":"n2","label":"ignored","operation":{"kind":"keep"}},
        {"id":"n3","label":"ignored","operation":{"kind":"keep"}},
        {"id":"new-text","label":"Final text","operation":{"kind":"stringify_json"}}
    ], "edges":[{"source":"n1","target":"n2"},{"source":"n2","target":"n3"},{"source":"n3","target":"new-text"}]}));
    let (status, repair) = send(
        app,
        "POST",
        &generate_path,
        Some(owner),
        Some(generate(saved, "repair")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{repair}");
    let shape = model
        .calls
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .clone()
        .unwrap();
    assert_eq!(
        shape["nodes"],
        json!([
            {"id":"n1","kind":"extract"},{"id":"n2","kind":"stringify_json"},{"id":"n3","kind":"parse_json"}
        ])
    );
    assert!(!shape.to_string().contains("triggered"));
    assert_eq!(
        send(
            app,
            "POST",
            &apply_path,
            Some(owner),
            Some(approve(repair, true))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        state
            .executions
            .get_history(flow_id, 50)
            .await
            .unwrap()
            .len(),
        1
    );
    run("new-text", json!("true")).await;
}

async fn check_reviewed_ai_array_filter(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    owner: &str,
) {
    use z8run_core::engine::EngineEvent;
    let flow = create_flow(app, owner, vec![], vec![]).await;
    let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
    let path = format!("/api/v1/flows/{flow}");
    let (_, before) = send(app, "GET", &path, Some(owner), None).await;
    let rows = json!([
        {"id": "A001", "payment":{"status":"paid"}},
        {"id": "A002", "payment":{"status":"Paid"}},
        {"id": "A003"},
        {"id": "A004", "payment":{"status":"paid"}}
    ]);
    let original = json!({"nodes":[
        {"id":"source","label":"Sample orders","operation":{"kind":"literal","value":rows.to_string()}},
        {"id":"parse","label":"Parse orders","operation":{"kind":"parse_json"}},
        {"id":"filter","label":"Keep paid orders","operation":{
            "kind":"filter_array_eq","path":"payment.status","equals":"paid"}},
        {"id":"finish","label":"Output JSON text","operation":{"kind":"stringify_json"}}
    ], "edges":[{"source":"source","target":"parse"},{"source":"parse","target":"filter"},
                 {"source":"filter","target":"finish"}]});
    let generate_path = format!("{path}/drafts/generate");
    let prompt = json!({
        "base_updated_at":before["updated_at"], "intent":"create", "allow_model_request":true,
        "instruction":"Parse the four synthetic sample orders A001–A004, keep exact paid orders, and return JSON text"
    });
    let mut forbidden = original.clone();
    forbidden["nodes"][2]["operation"]["equals"] = json!("vault:provider-token");
    let mut unrecognized = original.clone();
    unrecognized["nodes"][2]["operation"]["code"] = json!("not allowed");
    let mut malformed = original.clone();
    malformed["nodes"][2]["operation"]["path"] = json!("payment..status");
    for draft in [forbidden, unrecognized, malformed] {
        model.push(draft);
        assert_eq!(
            send(
                app,
                "POST",
                &generate_path,
                Some(owner),
                Some(prompt.clone())
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    model.push(original);
    let (status, preview) = send(app, "POST", &generate_path, Some(owner), Some(prompt)).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(
        preview["canvas_nodes"][2]["data"]["config"],
        json!({"action":"filter_array_eq","path":"payment.status","equals":"paid"})
    );
    assert_eq!(preview["canvas_edges"].as_array().unwrap().len(), 3);
    let (_, still_before) = send(app, "GET", &path, Some(owner), None).await;
    assert_eq!(still_before["updated_at"], before["updated_at"]);

    let apply = format!("{path}/drafts/apply");
    let mut confirmation =
        json!({"confirmed":false,"review_id":preview["review_id"],"proposal":preview["proposal"]});
    assert_eq!(
        send(app, "POST", &apply, Some(owner), Some(confirmation.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    confirmation["confirmed"] = json!(true);
    let (status, saved) = send(app, "POST", &apply, Some(owner), Some(confirmation)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["published"], false);
    assert!(state
        .executions
        .get_history(flow_id, 50)
        .await
        .unwrap()
        .is_empty());

    // Repair receives only aliases, kinds and connections, not the example or predicate.
    model.push(json!({"nodes":[
        {"id":"n1","label":"keep","operation":{"kind":"keep"}},
        {"id":"n2","label":"keep","operation":{"kind":"keep"}},
        {"id":"n3","label":"keep","operation":{"kind":"keep"}},
        {"id":"n4","label":"keep","operation":{"kind":"keep"}}
    ], "edges":[{"source":"n1","target":"n2"},{"source":"n2","target":"n3"},
                 {"source":"n3","target":"n4"}]}));
    let (status, replay) = send(
        app,
        "POST",
        &generate_path,
        Some(owner),
        Some(json!({
            "base_updated_at":saved["updated_at"], "intent":"repair", "allow_model_request":true,
            "instruction":"Keep the steps intact"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let shape = model
        .calls
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .1
        .clone()
        .unwrap();
    assert_eq!(
        shape["nodes"][2],
        json!({"id":"n3","kind":"filter_array_eq"})
    );
    assert!(!shape.to_string().contains("payment"));
    assert!(!shape.to_string().contains("A001"));
    assert_eq!(
        replay["canvas_nodes"][2]["data"]["config"],
        preview["canvas_nodes"][2]["data"]["config"]
    );

    let mut events = state.engine.subscribe_events();
    let (status, started) = deploy(app, owner, &flow).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["status"], "running");
    let output_id = uuid::Uuid::parse_str(started["node_map"]["finish"].as_str().unwrap()).unwrap();
    let trace_id = uuid::Uuid::parse_str(started["trace_id"].as_str().unwrap()).unwrap();
    let actual = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut output = None;
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::NodeCompleted {
                    flow_id: work,
                    node_id,
                    output_preview,
                    ..
                } if work == flow_id && node_id == output_id => output = output_preview,
                EngineEvent::FlowCompleted { trace_id: work, .. } if work == trace_id => {
                    break output
                }
                EngineEvent::FlowError {
                    trace_id: work,
                    error,
                    ..
                } if work == trace_id => panic!("{error}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(actual.as_str().unwrap()).unwrap(),
        json!([rows[0], rows[3]])
    );
    assert_eq!(
        await_execution(app, owner, &flow, &started["trace_id"]).await["status"],
        "completed"
    );
}

async fn check_vietnamese_business_acceptance(
    app: &Router,
    state: &AppState,
    model: &ScriptedModel,
    owner: &str,
) {
    use z8run_core::engine::EngineEvent;
    let suite: Value =
        serde_json::from_str(include_str!("../../../scripts/fixtures/ai-orders-vi.json")).unwrap();

    // A model double supplies candidate behavior, not language-understanding evidence.
    // Two candidate layouts have disjoint IDs and different step counts.
    // The last run is a valid draft that deliberately fails the business requirement.
    for (index, outcome) in [true, true, false].into_iter().enumerate() {
        let case = &suite["cases"][index % 2];
        let rows = &case["rows"];
        let expected = Value::Array(
            case["expectedIndices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| rows[i.as_u64().unwrap() as usize].clone())
                .collect(),
        );
        let flow = create_flow(app, owner, vec![], vec![]).await;
        let flow_id = uuid::Uuid::parse_str(&flow).unwrap();
        let path = format!("/api/v1/flows/{flow}");
        let generate_path = format!("{path}/drafts/generate");
        let (_, original) = send(app, "GET", &path, Some(owner), None).await;
        let instruction = format!(
            "{}\nDữ liệu mẫu: {}",
            suite["instruction"].as_str().unwrap(),
            rows
        );
        let mut input = json!({"base_updated_at":original["updated_at"], "intent":"create",
            "instruction":instruction, "allow_model_request":false});

        if index == 0 {
            let calls = model.calls.lock().unwrap().len();
            assert_eq!(
                send(
                    app,
                    "POST",
                    &generate_path,
                    Some(owner),
                    Some(input.clone())
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                model.calls.lock().unwrap().len(),
                calls,
                "no model contact without consent"
            );
            input["allow_model_request"] = json!(true);
            // No scripted response models an unusable provider response; this
            // is a different outcome from receiving an unsupported operation.
            assert_eq!(
                send(
                    app,
                    "POST",
                    &generate_path,
                    Some(owner),
                    Some(input.clone())
                )
                .await
                .0,
                StatusCode::BAD_GATEWAY
            );
            model.push(json!({"nodes":[{"id":"prohibited","label":"Not local",
                "operation":{"kind":"http_request"}}],"edges":[]}));
            assert_eq!(
                send(
                    app,
                    "POST",
                    &generate_path,
                    Some(owner),
                    Some(input.clone())
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        input["allow_model_request"] = json!(true);
        let filter = json!({"kind":"filter_array_eq","path":"status","equals":"paid"});
        let returned = match index {
            0 => json!({"nodes":[
              {"id":"du-lieu","label":"Dữ liệu mẫu","operation":{"kind":"literal","value":rows.to_string()}},
              {"id":"giai-ma","label":"Đọc JSON","operation":{"kind":"parse_json"}},
              {"id":"giu-don","label":"Chỉ giữ đơn đã trả","operation":filter},
              {"id":"xuat","label":"Trả JSON","operation":{"kind":"stringify_json"}}
            ], "edges":[{"source":"du-lieu","target":"giai-ma"},{"source":"giai-ma","target":"giu-don"},
                         {"source":"giu-don","target":"xuat"}]}),
            1 => json!({"nodes":[
              {"id":"mau","label":"Danh sách mẫu","operation":{"kind":"literal","value":rows}},
              {"id":"ket-qua","label":"Kết quả","operation":filter}
            ], "edges":[{"source":"mau","target":"ket-qua"}]}),
            _ => json!({"nodes":[
              {"id":"sai","label":"Sai yêu cầu","operation":{"kind":"literal","value":rows}}
            ], "edges":[]}),
        };
        model.push(returned);
        let (status, preview) = send(app, "POST", &generate_path, Some(owner), Some(input)).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert!(preview["requires_review"] == true);
        let sent = model.calls.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            sent,
            (instruction, None),
            "new drafts receive the business prompt and sample only"
        );
        let (_, unchanged) = send(app, "GET", &path, Some(owner), None).await;
        assert_eq!(unchanged["updated_at"], original["updated_at"]);
        assert_eq!(unchanged["deployed"], false);
        assert!(state
            .executions
            .get_history(flow_id, 50)
            .await
            .unwrap()
            .is_empty());

        let apply = format!("{path}/drafts/apply");
        let mut approval = json!({"confirmed":false,
            "review_id":preview["review_id"],"proposal":preview["proposal"]});
        assert_eq!(
            send(app, "POST", &apply, Some(owner), Some(approval.clone()))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        approval["confirmed"] = json!(true);
        let (status, saved) = send(app, "POST", &apply, Some(owner), Some(approval)).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["published"], false);
        assert!(state
            .executions
            .get_history(flow_id, 50)
            .await
            .unwrap()
            .is_empty());

        let edges = preview["canvas_edges"].as_array().unwrap();
        let sinks = preview["canvas_nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| !edges.iter().any(|edge| edge["source"] == node["id"]))
            .collect::<Vec<_>>();
        assert_eq!(sinks.len(), 1, "one business result is required");
        let terminal_id = sinks[0]["id"].as_str().unwrap();
        let mut events = state.engine.subscribe_events();
        let (status, started) = deploy(app, owner, &flow).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(started["status"], "running");
        let terminal =
            uuid::Uuid::parse_str(started["node_map"][terminal_id].as_str().unwrap()).unwrap();
        let trace = uuid::Uuid::parse_str(started["trace_id"].as_str().unwrap()).unwrap();
        let actual = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut result = None;
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::NodeCompleted {
                        flow_id: work,
                        node_id,
                        output_preview,
                        ..
                    } if work == flow_id && node_id == terminal => result = output_preview,
                    EngineEvent::FlowCompleted { trace_id, .. } if trace == trace_id => {
                        break result
                    }
                    EngineEvent::FlowError {
                        trace_id, error, ..
                    } if trace == trace_id => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap()
        .unwrap();
        let decoded = actual
            .as_str()
            .map(|text| serde_json::from_str::<Value>(text).unwrap())
            .unwrap_or(actual);
        assert_eq!(
            decoded == expected,
            outcome,
            "score by expected terminal output, not draft or node names"
        );
        assert_eq!(
            await_execution(app, owner, &flow, &started["trace_id"]).await["status"],
            "completed"
        );
    }
}

async fn check_reviewed_apply(app: &Router, state: &AppState, alice: &str, bob: &str) {
    let flow = create_flow(
        app,
        alice,
        vec![trigger("hook", "/saved", json!({})), http_out("reply", 201)],
        vec![edge("hook", "reply")],
    )
    .await;
    assert_eq!(deploy(app, alice, &flow).await.0, StatusCode::OK);
    let flow_path = format!("/api/v1/flows/{flow}");
    let (_, saved) = send(app, "GET", &flow_path, Some(alice), None).await;
    let proposal = json!({"base_updated_at":saved["updated_at"],
        "nodes":[{"id":"new","label":"A reviewed change","operation":{"kind":"literal","value":42}}],
        "edges":[]});
    let preview_path = format!("{flow_path}/drafts/preview");
    let apply_path = format!("{flow_path}/drafts/apply");
    let (status, preview) = send(app, "POST", &preview_path, Some(alice), Some(proposal)).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut request =
        json!({"confirmed":false,"review_id":preview["review_id"],"proposal":preview["proposal"]});
    assert_eq!(
        send(app, "POST", &apply_path, Some(alice), Some(request.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    request["confirmed"] = true.into();
    assert_eq!(
        send(app, "POST", &apply_path, Some(bob), Some(request.clone()))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let mut altered = request.clone();
    altered["proposal"]["nodes"][0]["operation"]["value"] = 43.into();
    assert_eq!(
        send(app, "POST", &apply_path, Some(alice), Some(altered))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    let (first, second) = tokio::join!(
        send(app, "POST", &apply_path, Some(alice), Some(request.clone())),
        send(app, "POST", &apply_path, Some(alice), Some(request.clone()))
    );
    let statuses = [first.0, second.0];
    assert!(
        statuses.contains(&StatusCode::OK) && statuses.contains(&StatusCode::CONFLICT),
        "{first:?} {second:?}"
    );
    assert_eq!(
        send(app, "POST", &apply_path, Some(alice), Some(request))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (_, current) = send(app, "GET", &flow_path, Some(alice), None).await;
    assert_eq!(
        current["canvas_nodes"][0]["data"]["config"]["outputValue"],
        42
    );
    assert_eq!(current["deployed"], true);
    assert!(state
        .executions
        .get_history(uuid::Uuid::parse_str(&flow).unwrap(), 50)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(hook(app, &flow, "/saved", None).await, StatusCode::CREATED);
}

#[tokio::test]
async fn hook_and_flow_ownership_security() {
    let (app, state, model) = test_app().await;
    let alice = register(&app, "alice").await;
    let bob = register(&app, "bob").await;
    check_google_sheets_vault_persistence(&app, &alice).await;
    check_failed_run_retry(&app, &state, &alice, &bob).await;
    check_pinned_retry_revision(&app, &state, &alice, &bob).await;
    check_webhook_error_workflow(&app, &state, &alice, &bob).await;
    check_llm_error_routing(&app, &state, &alice).await;
    check_manual_subflows(&app, &state, &alice, &bob).await;
    check_published_subflows(&app, &state, &alice, &bob).await;
    check_google_calendar_import_requires_vault(&app, &alice, &bob).await;
    check_draft_preview_is_read_only(&app, &state, &alice, &bob).await;
    check_account_ai_settings(&app, &model, &alice, &bob).await;
    check_model_drafts(&app, &state, &model, &alice, &bob).await;
    check_busy_model_admission(&app, &state, &model, &alice, &bob).await;
    check_reviewed_apply(&app, &state, &alice, &bob).await;
    check_ai_field_mapping_execution(&app, &state, &model, &alice).await;
    check_ai_json_text_round_trip(&app, &state, &model, &alice).await;
    check_reviewed_ai_array_filter(&app, &state, &model, &alice).await;
    check_vietnamese_business_acceptance(&app, &state, &model, &alice).await;

    let (nodes, edges) = two_trigger_canvas(201);
    let flow = create_flow(&app, &alice, nodes, edges).await;
    let (status, body) = deploy(&app, &alice, &flow).await;
    assert_eq!(status, StatusCode::OK, "deploy: {body}");
    assert_eq!(body["status"], "deployed");

    // ── A-01: each route enforces its OWN trigger's policy and runs only
    // that trigger's branch.
    assert_eq!(
        hook(&app, &flow, "/secure", None).await,
        StatusCode::UNAUTHORIZED,
        "anonymous call to the bearer-protected route must be rejected, \
         even though the first trigger on the canvas has no auth"
    );
    assert_eq!(
        hook(&app, &flow, "/secure", Some("wrong")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        hook(&app, &flow, "/secure", Some("s3cret")).await,
        StatusCode::ACCEPTED,
        "valid bearer must run the secure branch (http-out 202)"
    );
    assert_eq!(
        hook(&app, &flow, "/open", None).await,
        StatusCode::CREATED,
        "open route must run only the open branch (http-out 201)"
    );
    assert_eq!(
        hook(&app, &flow, "/magic", None).await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "unknown authType must fail closed, not let the request through"
    );

    // ── A-05: editing the canvas does not change the deployed version.
    let (nodes, edges) = two_trigger_canvas(299);
    save_canvas(&app, &alice, &flow, nodes, edges).await;
    assert_eq!(
        hook(&app, &flow, "/open", None).await,
        StatusCode::CREATED,
        "hooks must keep running the deployed snapshot until redeploy"
    );
    let (status, _) = deploy(&app, &alice, &flow).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        hook(&app, &flow, "/open", None).await.as_u16(),
        299,
        "after redeploy the new version runs"
    );

    // ── A-06: bounded body, bounded concurrency, and cancellation on timeout.
    let big = "x".repeat(8 * 1024);
    let (status, _) = send(
        &app,
        "POST",
        &format!("/hook/{flow}/open"),
        None,
        Some(json!({ "blob": big })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "body over the hook limit"
    );

    // A slow flow: trigger -> 3s delay -> http-out. With a 1s hook timeout the
    // caller gets 504 and the execution must be cancelled, not left running.
    let slow = create_flow(
        &app,
        &alice,
        vec![
            trigger("t_slow", "/slow", json!({"authType": "none"})),
            json!({"id": "wait", "data": {"type": "delay", "label": "wait", "config": {"delayMs": 3000}}}),
            http_out("out_slow", 200),
        ],
        vec![edge("t_slow", "wait"), edge("wait", "out_slow")],
    )
    .await;
    assert_eq!(deploy(&app, &alice, &slow).await.0, StatusCode::OK);
    let slow_id: uuid::Uuid = slow.parse().unwrap();

    assert_eq!(
        hook(&app, &slow, "/slow", None).await,
        StatusCode::GATEWAY_TIMEOUT
    );
    let still_running = async {
        for _ in 0..40 {
            if !state.engine.active_flow_ids().await.contains(&slow_id) {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        true
    }
    .await;
    assert!(
        !still_running,
        "a timed-out hook execution must be cancelled, not keep running for 3s"
    );
    // R-02: the history records it as stopped instead of running forever.
    let mut last_status = String::new();
    for _ in 0..40 {
        let history = state.executions.get_history(slow_id, 1).await.unwrap();
        last_status = history
            .first()
            .map(|e| e.status.clone())
            .unwrap_or_default();
        if last_status != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        last_status, "stopped",
        "a cancelled run must not stay running"
    );

    // Concurrency limit 1: while one slow call holds the slot, a second is 429.
    let (first, second) = tokio::join!(hook(&app, &slow, "/slow", None), async {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        hook(&app, &slow, "/slow", None).await
    });
    assert_eq!(first, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        second,
        StatusCode::TOO_MANY_REQUESTS,
        "second concurrent call is rejected"
    );

    // ── A-02: another user can neither stop nor probe the flow.
    let (status, _) = send(
        &app,
        "POST",
        &format!("/api/v1/flows/{flow}/stop"),
        Some(&bob),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "bob must not stop alice's flow"
    );
    assert_eq!(
        hook(&app, &flow, "/open", None).await.as_u16(),
        299,
        "bob's attempt must not have undeployed the flow"
    );

    // The owner can stop it, and stopping retires the public hooks.
    let tracked_before = state.hook_limits.tracked_flows();
    let (status, _) = send(
        &app,
        "POST",
        &format!("/api/v1/flows/{flow}/stop"),
        Some(&alice),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        hook(&app, &flow, "/open", None).await,
        StatusCode::NOT_FOUND,
        "a stopped flow must stop accepting webhooks"
    );
    // R-07: its concurrency slots are forgotten too.
    assert_eq!(state.hook_limits.tracked_flows(), tracked_before - 1);

    // ── Duplicate method + path across triggers is an ambiguous deploy.
    let dup = create_flow(
        &app,
        &alice,
        vec![
            trigger("a", "/same", json!({"authType": "none"})),
            trigger("b", "/same", json!({"authType": "none"})),
        ],
        vec![],
    )
    .await;
    let (status, body) = deploy(&app, &alice, &dup).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "duplicate routes: {body}");
    check_facebook_pages_vault_routes(&app, &state, &alice, &bob).await;
}

async fn check_facebook_pages_vault_routes(app: &Router, state: &AppState, alice: &str, bob: &str) {
    use std::sync::Mutex;
    use z8run_core::engine::{NodeExecutor, NodeExecutorFactory};
    use z8run_core::error::{Z8Error, Z8Result};

    #[derive(Default)]
    struct Capture(Mutex<Vec<Value>>);

    #[async_trait::async_trait]
    impl NodeExecutorFactory for Capture {
        async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
            self.0.lock().unwrap().push(config);
            // Stop here; this API test never makes a Graph request.
            Err(Z8Error::Internal(
                "fixture capture stopped execution".into(),
            ))
        }

        fn node_type(&self) -> &str {
            "facebook-pages"
        }
    }

    let capture = Arc::new(Capture::default());
    state.engine.register_node_type(capture.clone()).await;
    let fixture_token = "nonsecret_local_meta_fixture";
    let reference = "vault:facebook-fixture";
    let nodes = |token: &str| {
        vec![json!({"id":"page","data":{"type":"facebook-pages",
            "config":{"action":"listPublishedPosts","limit":5,"pageId":"12345678901234567890123","token":token}}})]
    };
    let flow = create_flow(app, alice, nodes(""), vec![]).await;
    let detail = format!("/api/v1/flows/{flow}");
    let import = |token: &str| json!({"flow":{"name":"Page demo","canvas_nodes":nodes(token),"canvas_edges":[]}});
    let import_path = "/api/v1/flows/import";
    assert_eq!(
        send(
            app,
            "PUT",
            &detail,
            Some(alice),
            Some(json!({"canvas_nodes":nodes(fixture_token)}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "POST",
            import_path,
            Some(alice),
            Some(import(fixture_token))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        send(
            app,
            "POST",
            "/api/v1/vault",
            Some(alice),
            Some(json!({"key":"facebook-fixture","value":fixture_token}))
        )
        .await
        .0,
        StatusCode::OK
    );
    save_canvas(app, alice, &flow, nodes(reference), vec![]).await;

    let (status, detail_body) = send(app, "GET", &detail, Some(alice), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        detail_body["canvas_nodes"][0]["data"]["config"]["token"],
        reference
    );
    assert_eq!(
        detail_body["canvas_nodes"][0]["data"]["config"]["action"],
        "listPublishedPosts"
    );
    assert_eq!(detail_body["canvas_nodes"][0]["data"]["config"]["limit"], 5);
    assert!(!detail_body.to_string().contains(fixture_token));

    let (status, bob_flow) =
        send(app, "POST", import_path, Some(bob), Some(import(reference))).await;
    assert_eq!(status, StatusCode::OK, "{bob_flow}");
    let bob_flow = bob_flow["id"].as_str().unwrap();
    for (who, flow) in [(alice, flow.as_str()), (bob, bob_flow)] {
        let (status, started) = deploy(app, who, flow).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        assert_eq!(
            await_execution(app, who, flow, &started["trace_id"]).await["status"],
            "error"
        );
    }
    {
        let configs = capture.0.lock().unwrap();
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0]["token"], fixture_token);
        assert_eq!(configs[1]["token"], reference);
        assert!(configs
            .iter()
            .all(|config| config["action"] == "listPublishedPosts" && config["limit"] == 5));
    }
    state
        .engine
        .register_node_type(Arc::new(
            z8run_core::nodes::facebook_pages::FacebookPagesNodeFactory,
        ))
        .await;
}
