//! Synthetic draft-model QA through the real authenticated API and workflow engine.
//! A fake model controls response/error cases; no last-mile provider is implied.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;
use z8run_api::{
    build_router,
    draft_model::{DraftModel, DraftModelError},
    state::AppState,
};
use z8run_core::engine::EngineEvent;
use z8run_storage::{
    credential_vault::{CredentialVault, PgCredentialVault, SqliteCredentialVault},
    postgres::PgStorage,
    repository::{ExecutionRepository, FlowRepository, UserRepository},
    sqlite::SqliteStorage,
};

type Repositories = (
    Arc<dyn FlowRepository>,
    Arc<dyn UserRepository>,
    Arc<dyn ExecutionRepository>,
    Arc<dyn CredentialVault>,
);

async fn repositories() -> Repositories {
    if let Ok(raw) = std::env::var("Z8_AI_GENERATE_TEST_POSTGRES_URL") {
        let url = url::Url::parse(&raw).expect("explicit disposable PostgreSQL URL");
        assert!(
            matches!(url.scheme(), "postgres" | "postgresql")
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                && url.path() == "/ai_generate_qa_test"
                && url.query().is_none()
                && url.fragment().is_none(),
            "use a disposable loopback database ai_generate_qa_test with no URL options"
        );
        let db = Arc::new(PgStorage::new(&raw).await.unwrap());
        db.migrate().await.unwrap();
        let vault = Arc::new(PgCredentialVault::new(
            db.pool().clone(),
            "synthetic-vault-only",
        ));
        eprintln!("AI Generate QA: disposable PostgreSQL");
        return (db.clone(), db.clone(), db, vault);
    }
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let db = Arc::new(SqliteStorage::from_pool(pool.clone()));
    db.migrate().await.unwrap();
    let vault = Arc::new(SqliteCredentialVault::new(pool, "synthetic-vault-only"));
    eprintln!("AI Generate QA: in-memory SQLite");
    (db.clone(), db.clone(), db, vault)
}

#[derive(Default)]
struct Model {
    steps: Mutex<VecDeque<Option<String>>>,
    calls: Mutex<Vec<(String, Option<Value>)>>,
}

#[async_trait::async_trait]
impl DraftModel for Model {
    async fn propose(
        &self,
        instruction: &str,
        shape: Option<Value>,
    ) -> Result<String, DraftModelError> {
        self.calls
            .lock()
            .unwrap()
            .push((instruction.to_owned(), shape));
        self.steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call")
            .ok_or(DraftModelError)
    }
}

async fn request(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, Option<String>) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(bearer) = bearer {
        request = request.header("authorization", format!("Bearer {bearer}"));
    }
    let request = if let Some(body) = body {
        request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
    } else {
        request.body(Body::empty())
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .split(';')
                .next()?
                .strip_prefix("z8_session=")
                .map(str::to_owned)
        });
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        cookie,
    )
}

async fn register(app: &Router) -> String {
    let user = format!("gen{}", Uuid::new_v4().simple());
    let (status, result, token) = request(app, "POST", "/auth/register", None, Some(json!({
        "email": format!("{user}@example.test"), "username": user, "password":"Generate-test-only-2026!"
    }))).await;
    assert_eq!(status, StatusCode::OK, "synthetic register: {result}");
    token.expect("signed session only in the cookie")
}

fn node(id: &str, operation: Value) -> Value {
    json!({"id": id, "label": id, "operation": operation})
}

#[tokio::test]
async fn generate_fails_closed_and_reviewed_graph_runs_only_after_start() {
    for name in [
        "Z8_RATE_LIMIT_API",
        "Z8_RATE_LIMIT_AUTH",
        "Z8_RATE_LIMIT_HOOK",
    ] {
        std::env::set_var(name, "0");
    }
    let (flows, users, executions, vault) = repositories().await;
    let model = Arc::new(Model::default());
    let state = Arc::new(
        AppState::new(
            flows,
            users,
            executions,
            vault,
            "synthetic-jwt-only".into(),
            0,
        )
        .with_draft_model(model.clone()),
    );
    z8run_core::nodes::register_builtin_nodes(&state.engine).await;
    let app = build_router(state.clone());
    let owner = register(&app).await;
    let stranger = register(&app).await;
    let (status, new, _) = request(
        &app,
        "POST",
        "/api/v1/flows",
        Some(&owner),
        Some(json!({"name":"Synthetic QA"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{new}");
    let flow: Uuid = serde_json::from_value(new["id"].clone()).unwrap();
    let path = format!("/api/v1/flows/{flow}");
    let generate = format!("{path}/drafts/generate");
    let apply = format!("{path}/drafts/apply");
    let (_, original, _) = request(&app, "GET", &path, Some(&owner), None).await;
    let instruction =
        "Chọn mã, số lượng bằng 0 và trạng thái tắt từ mẫu, đổi tên trường; không tự lưu hay chạy.";
    let input = json!({"instruction": instruction, "intent": "create", "allow_model_request": true,
        "base_updated_at": original["updated_at"]});
    let mut no_consent = input.clone();
    no_consent["allow_model_request"] = false.into();
    let mut too_long = input.clone();
    too_long["instruction"] = "é".repeat(1001).into();
    for (label, who, body, expected) in [
        (
            "no consent",
            owner.as_str(),
            no_consent,
            StatusCode::BAD_REQUEST,
        ),
        (
            "prompt over 2000 UTF-8 bytes",
            owner.as_str(),
            too_long,
            StatusCode::BAD_REQUEST,
        ),
        (
            "another owner's draft",
            stranger.as_str(),
            input.clone(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            request(&app, "POST", &generate, Some(who), Some(body))
                .await
                .0,
            expected,
            "{label}"
        );
    }
    assert!(
        model.calls.lock().unwrap().is_empty(),
        "invalid inputs must not reach model"
    );

    let good = json!({
        "nodes":[
            node("sample",json!({"kind":"literal","value":{"order":{"sku":"A1","qty":0,"active":false},"omit":"private-synthetic"}})),
            node("map",json!({"kind":"map_fields","mappings":[{"from":"order.sku","to":"code"},{"from":"order.qty","to":"quantity"},{"from":"order.active","to":"enabled"}]})),
            node("output",json!({"kind":"stringify_json"}))
        ],
        "edges":[{"source":"sample","target":"map"},{"source":"map","target":"output"}]
    });
    let mutate = |key: &str, value: Value| {
        let mut candidate = good.clone();
        candidate[key] = value;
        candidate.to_string()
    };
    let forged_approval = mutate("confirmed", true.into());
    let extra_runtime_field = {
        let mut candidate = good.clone();
        candidate["nodes"][0]["operation"]["publish"] = true.into();
        candidate.to_string()
    };
    let too_many_nodes = mutate(
        "nodes",
        Value::Array(
            (0..33)
                .map(|n| node(&format!("n{n}"), json!({"kind":"pass"})))
                .collect(),
        ),
    );
    let too_many_edges = mutate(
        "edges",
        Value::Array(vec![json!({"source":"sample","target":"map"}); 65]),
    );
    let invalid_candidates = [
        (
            "provider error",
            None,
            StatusCode::BAD_GATEWAY,
            "no usable proposal",
        ),
        (
            "over 64 KiB",
            Some(" ".repeat(64 * 1024 + 1)),
            StatusCode::BAD_REQUEST,
            "too large",
        ),
        (
            "invalid JSON",
            Some("{".to_owned()),
            StatusCode::BAD_REQUEST,
            "does not match the draft schema",
        ),
        (
            "provider forged approval",
            Some(forged_approval),
            StatusCode::BAD_REQUEST,
            "does not match the draft schema",
        ),
        (
            "provider invented publish flag",
            Some(extra_runtime_field),
            StatusCode::BAD_REQUEST,
            "does not match the draft schema",
        ),
        (
            "operation not in the draft catalog",
            Some(mutate(
                "nodes",
                json!([node("external", json!({"kind":"http_request"}))]),
            )),
            StatusCode::BAD_REQUEST,
            "does not match the draft schema",
        ),
        (
            "acyclic graph required",
            Some(mutate(
                "edges",
                json!([{"source":"sample","target":"map"},{"source":"map","target":"sample"}]),
            )),
            StatusCode::BAD_REQUEST,
            "acyclic",
        ),
        (
            "missing edge destination",
            Some(mutate(
                "edges",
                json!([{"source":"sample","target":"not-present"}]),
            )),
            StatusCode::BAD_REQUEST,
            "unknown node",
        ),
        (
            "33 nodes",
            Some(too_many_nodes),
            StatusCode::BAD_REQUEST,
            "1–32 nodes",
        ),
        (
            "65 edges",
            Some(too_many_edges),
            StatusCode::BAD_REQUEST,
            "64 connections",
        ),
    ];
    for (label, scripted, expected, message) in invalid_candidates {
        model.steps.lock().unwrap().push_back(scripted);
        let (status, response, _) =
            request(&app, "POST", &generate, Some(&owner), Some(input.clone())).await;
        assert_eq!(status, expected, "{label}: {response}");
        assert!(
            response.to_string().contains(message),
            "{label}: {response}"
        );
        let (_, stored, _) = request(&app, "GET", &path, Some(&owner), None).await;
        for key in ["updated_at", "canvas_nodes", "canvas_edges"] {
            assert_eq!(
                stored[key], original[key],
                "{label} unexpectedly changed {key}"
            );
        }
        assert!(
            state
                .executions
                .get_history(flow, 50)
                .await
                .unwrap()
                .is_empty(),
            "{label} unexpectedly executed"
        );
        eprintln!("rejected: {label}");
    }

    model
        .steps
        .lock()
        .unwrap()
        .push_back(Some(good.to_string()));
    let (status, review, _) = request(&app, "POST", &generate, Some(&owner), Some(input)).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["requires_review"], true);
    assert_eq!(review["proposal"]["nodes"], good["nodes"]);
    let (_, unmodified, _) = request(&app, "GET", &path, Some(&owner), None).await;
    assert_eq!(unmodified["updated_at"], original["updated_at"]);
    assert_eq!(unmodified["canvas_nodes"], original["canvas_nodes"]);
    let mut decision =
        json!({"confirmed": false, "review_id":review["review_id"], "proposal":review["proposal"]});
    assert_eq!(
        request(&app, "POST", &apply, Some(&owner), Some(decision.clone()))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    decision["confirmed"] = true.into();
    assert_eq!(
        request(
            &app,
            "POST",
            &apply,
            Some(&stranger),
            Some(decision.clone())
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let mut changed = decision.clone();
    changed["proposal"]["nodes"][0]["operation"]["value"]["order"]["qty"] = 9.into();
    assert_eq!(
        request(&app, "POST", &apply, Some(&owner), Some(changed))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, saved, _) =
        request(&app, "POST", &apply, Some(&owner), Some(decision.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["published"], false);
    assert_eq!(
        request(&app, "POST", &apply, Some(&owner), Some(decision))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert!(
        state
            .executions
            .get_history(flow, 50)
            .await
            .unwrap()
            .is_empty(),
        "Generate/Apply must not execute"
    );
    let expected_calls = 11;
    assert_eq!(
        model.calls.lock().unwrap().as_slice(),
        vec![(instruction.to_owned(), None); expected_calls].as_slice()
    );
    assert!(model.steps.lock().unwrap().is_empty());

    let mut events = state.engine.subscribe_events();
    let (status, started, _) =
        request(&app, "POST", &format!("{path}/start"), Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(started["status"], "running");
    let trace: Uuid = serde_json::from_value(started["trace_id"].clone()).unwrap();
    let output: Uuid = serde_json::from_value(started["node_map"]["output"].clone()).unwrap();
    let value = tokio::time::timeout(Duration::from_secs(5), async {
        let mut terminal = None;
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::NodeCompleted {
                    flow_id,
                    node_id,
                    output_preview,
                    ..
                } if flow_id == flow && node_id == output => terminal = output_preview,
                EngineEvent::FlowCompleted { trace_id, .. } if trace_id == trace => break terminal,
                EngineEvent::FlowError {
                    trace_id, error, ..
                } if trace_id == trace => panic!("manual Start failed: {error}"),
                _ => {}
            }
        }
    })
    .await
    .expect("manual Start did not complete")
    .expect("no terminal JSON");
    let actual: Value =
        serde_json::from_str(value.as_str().expect("serialized JSON string")).unwrap();
    assert_eq!(actual, json!({"code":"A1","quantity":0,"enabled":false}));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let records = state.executions.get_history(flow, 50).await.unwrap();
            if records
                .iter()
                .any(|record| record.trace_id == trace && record.status == "completed")
            {
                assert_eq!(
                    records.len(),
                    1,
                    "only the explicit Start may create history"
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("completed execution was not recorded");
    eprintln!("explicitly reviewed and started draft returned {actual}");
}
