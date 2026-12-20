//! AI repair contract: real router, persistence, and runtime; scripted local model double.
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
    if let Ok(raw) = std::env::var("Z8_AI_REPAIR_TEST_POSTGRES_URL") {
        let url = url::Url::parse(&raw).expect("disposable PostgreSQL URL");
        assert!(
            matches!(url.scheme(), "postgres" | "postgresql")
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
                && url.path() == "/ai_repair_qa_test"
                && url.query().is_none()
                && url.fragment().is_none(),
            "use a disposable loopback database ai_repair_qa_test with no URL options"
        );
        let db = Arc::new(PgStorage::new(&raw).await.unwrap());
        db.migrate().await.unwrap();
        let vault = Arc::new(PgCredentialVault::new(
            db.pool().clone(),
            "synthetic-repair-vault",
        ));
        eprintln!("AI Repair QA: disposable PostgreSQL");
        return (db.clone(), db.clone(), db, vault);
    }
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let db = Arc::new(SqliteStorage::from_pool(pool.clone()));
    db.migrate().await.unwrap();
    let vault = Arc::new(SqliteCredentialVault::new(pool, "synthetic-repair-vault"));
    eprintln!("AI Repair QA: in-memory SQLite");
    (db.clone(), db.clone(), db, vault)
}

#[derive(Default)]
struct Model {
    ready: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<(String, Option<Value>)>>,
}

#[async_trait::async_trait]
impl DraftModel for Model {
    async fn propose(
        &self,
        instruction: &str,
        existing: Option<Value>,
    ) -> Result<String, DraftModelError> {
        self.calls
            .lock()
            .unwrap()
            .push((instruction.into(), existing));
        self.ready
            .lock()
            .unwrap()
            .pop_front()
            .map(|draft| draft.to_string())
            .ok_or(DraftModelError)
    }
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    user: Option<&str>,
    body: Option<Value>,
    code: StatusCode,
) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    let req = if let Some(user) = user {
        req.header("authorization", format!("Bearer {user}"))
    } else {
        req
    };
    let req = req
        .body(
            body.map(|value| Body::from(value.to_string()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let actual = res.status();
    let bytes = to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert_eq!(actual, code, "{method} {path}: {parsed}");
    parsed
}

async fn register(app: &Router, username: &str) -> String {
    let req = Request::post("/auth/register").header("content-type", "application/json").body(Body::from(json!({
        "username":username,"email":format!("{username}@example.test"),"password":"Fixture-only-password-321!"
    }).to_string())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("z8_session=")
        .unwrap()
        .to_owned()
}

fn node(id: &str, kind: &str, label: &str, config: Value) -> Value {
    json!({"id":id,"data":{"type":kind,"label":label,"config":config}})
}
fn edge(source: &str, target: &str) -> Value {
    json!({"source":source,"target":target})
}

async fn workflow(app: &Router, owner: &str, nodes: Vec<Value>, edges: Vec<Value>) -> String {
    let created = request(
        app,
        "POST",
        "/api/v1/flows",
        Some(owner),
        Some(json!({"name":"Repair QA fixture"})),
        StatusCode::OK,
    )
    .await;
    let id = created["id"].as_str().unwrap();
    request(
        app,
        "PUT",
        &format!("/api/v1/flows/{id}"),
        Some(owner),
        Some(json!({
            "canvas_nodes":nodes,"canvas_edges":edges
        })),
        StatusCode::OK,
    )
    .await;
    id.to_owned()
}

async fn history(app: &Router, path: &str, owner: &str) -> Vec<Value> {
    request(
        app,
        "GET",
        &format!("{path}/executions"),
        Some(owner),
        None,
        StatusCode::OK,
    )
    .await["executions"]
        .as_array()
        .unwrap()
        .clone()
}

async fn terminal(app: &Router, path: &str, owner: &str, trace: &Value) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(record) = history(app, path, owner)
                .await
                .into_iter()
                .find(|row| row["trace_id"] == *trace && row["status"] != "running")
            {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("persisted terminal execution")
}

#[tokio::test]
async fn repair_a_failed_manual_workflow_requires_review_then_explicit_retry() {
    let (flows, users, executions, vault) = repositories().await;
    let model = Arc::new(Model::default());
    let state = Arc::new(
        AppState::new(
            flows,
            users,
            executions,
            vault,
            "synthetic-repair-auth-key".into(),
            0,
        )
        .with_draft_model(model.clone()),
    );
    z8run_core::nodes::register_builtin_nodes(&state.engine).await;
    let app = build_router(state.clone());
    let owner = register(&app, "repair-owner").await;
    let stranger = register(&app, "repair-stranger").await;
    let rows = json!([
        {"id":"S101","payment":{"status":"paid"}},
        {"id":"S102","payment":{"status":"Paid"}},
        {"id":"S103"},
        {"id":"S104","payment":{"status":"paid"}}
    ]);
    let source = node(
        "fixture-source",
        "function",
        "Sentinel source label",
        json!({"outputValue":rows.to_string()}),
    );
    let filter = node(
        "fixture-filter",
        "json",
        "Sentinel filter label",
        json!({
            "action":"filter_array_eq","path":"payment.status","equals":"paid"
        }),
    );
    let id = workflow(
        &app,
        &owner,
        vec![source.clone(), filter.clone()],
        vec![edge("fixture-source", "fixture-filter")],
    )
    .await;
    let path = format!("/api/v1/flows/{id}");
    let generate_path = format!("{path}/drafts/generate");
    let apply_path = format!("{path}/drafts/apply");
    let saved = request(&app, "GET", &path, Some(&owner), None, StatusCode::OK).await;
    let first = request(
        &app,
        "POST",
        &format!("{path}/start"),
        Some(&owner),
        None,
        StatusCode::OK,
    )
    .await;
    let failure = terminal(&app, &path, &owner, &first["trace_id"]).await;
    assert_eq!(failure["status"], "error");
    let error = failure["error"].as_str().expect("recorded runtime failure");
    assert!(error.contains("JSON array filter requires an array"));
    assert!(!error.contains("S101"));

    let instruction =
        "Insert a JSON parser before the array filter. Keep the source and filter unchanged.";
    let generate = json!({"base_updated_at":saved["updated_at"],"instruction":instruction,"intent":"repair","allow_model_request":true});
    let mut no_consent = generate.clone();
    no_consent["allow_model_request"] = false.into();
    request(
        &app,
        "POST",
        &generate_path,
        Some(&owner),
        Some(no_consent),
        StatusCode::BAD_REQUEST,
    )
    .await;
    request(
        &app,
        "POST",
        &generate_path,
        Some(&stranger),
        Some(generate.clone()),
        StatusCode::NOT_FOUND,
    )
    .await;

    // Repair takes a user instruction, not a failed execution as input.
    let mut execution_bound = generate.clone();
    execution_bound["execution_id"] = failure["id"].clone();
    request(
        &app,
        "POST",
        &generate_path,
        Some(&owner),
        Some(execution_bound),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;

    // Distinguish unsupported repair of published hooks from safe draft edits.
    let published = workflow(
        &app,
        &owner,
        vec![
            node(
                "hook",
                "webhook-trigger",
                "Independent published hook",
                json!({"method":"POST","path":"/keep-live"}),
            ),
            node(
                "reply",
                "http-out",
                "Independent response",
                json!({"statusCode":201}),
            ),
        ],
        vec![edge("hook", "reply")],
    )
    .await;
    let published_path = format!("/api/v1/flows/{published}");
    request(
        &app,
        "POST",
        &format!("{published_path}/start"),
        Some(&owner),
        None,
        StatusCode::OK,
    )
    .await;
    let live = request(
        &app,
        "GET",
        &published_path,
        Some(&owner),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(live["deployed"], true);
    let mut unsupported = generate.clone();
    unsupported["base_updated_at"] = live["updated_at"].clone();
    let rejected = request(
        &app,
        "POST",
        &format!("{published_path}/drafts/generate"),
        Some(&owner),
        Some(unsupported),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(rejected
        .to_string()
        .contains("outside the draft repair scope"));
    assert!(model.calls.lock().unwrap().is_empty());

    let candidate = json!({"nodes":[
        {"id":"n1","label":"ignored","operation":{"kind":"keep"}},
        {"id":"new-parse","label":"Parse incoming JSON text","operation":{"kind":"parse_json"}},
        {"id":"n2","label":"ignored","operation":{"kind":"keep"}}
    ],"edges":[edge("n1","new-parse"),edge("new-parse","n2")]});
    let mut unknown_alias = candidate.clone();
    unknown_alias["nodes"][2]["id"] = "unknown".into();
    let mut unknown_operation = candidate.clone();
    unknown_operation["nodes"][1]["operation"] = json!({"kind":"http_request"});
    let mut cycle = candidate.clone();
    cycle["edges"]
        .as_array_mut()
        .unwrap()
        .push(edge("n2", "n1"));
    for invalid in [unknown_alias, unknown_operation, cycle] {
        model.ready.lock().unwrap().push_back(invalid);
        request(
            &app,
            "POST",
            &generate_path,
            Some(&owner),
            Some(generate.clone()),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    model.ready.lock().unwrap().push_back(candidate);
    let preview = request(
        &app,
        "POST",
        &generate_path,
        Some(&owner),
        Some(generate),
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["requires_review"], true);
    assert_eq!(
        preview["changes"],
        json!({
            "added_nodes":["new-parse"],"updated_nodes":[],"removed_nodes":[],"added_edges":2,"removed_edges":1
        })
    );
    assert_eq!(
        preview["canvas_nodes"][0]["data"]["config"],
        source["data"]["config"]
    );
    assert_eq!(
        preview["canvas_nodes"][2]["data"]["config"],
        filter["data"]["config"]
    );
    assert_eq!(
        *model.calls.lock().unwrap(),
        vec![
            (
                instruction.to_owned(),
                Some(json!({
                    "nodes":[{"id":"n1","kind":"literal"},{"id":"n2","kind":"filter_array_eq"}],
                    "edges":[edge("n1","n2")]
                }))
            );
            4
        ]
    );
    let unchanged = request(&app, "GET", &path, Some(&owner), None, StatusCode::OK).await;
    assert_eq!(unchanged["updated_at"], saved["updated_at"]);
    assert_eq!(unchanged["canvas_nodes"], saved["canvas_nodes"]);
    assert_eq!(history(&app, &path, &owner).await, vec![failure.clone()]);

    let approval =
        json!({"confirmed":true,"review_id":preview["review_id"],"proposal":preview["proposal"]});
    let mut unconfirmed = approval.clone();
    unconfirmed["confirmed"] = false.into();
    let mut tampered = approval.clone();
    tampered["proposal"]["nodes"][2]["operation"]["equals"] = "Paid".into();
    for (actor, input, status) in [
        (&owner, unconfirmed, StatusCode::BAD_REQUEST),
        (&stranger, approval.clone(), StatusCode::NOT_FOUND),
        (&owner, tampered, StatusCode::BAD_REQUEST),
    ] {
        request(&app, "POST", &apply_path, Some(actor), Some(input), status).await;
    }
    let applied = request(
        &app,
        "POST",
        &apply_path,
        Some(&owner),
        Some(approval.clone()),
        StatusCode::OK,
    )
    .await;
    assert_eq!(applied["published"], false);
    assert_eq!(history(&app, &path, &owner).await, vec![failure.clone()]);
    request(
        &app,
        "POST",
        &apply_path,
        Some(&owner),
        Some(approval),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        request(&app, "GET", &path, Some(&owner), None, StatusCode::OK).await["deployed"],
        false
    );

    let mut events = state.engine.subscribe_events();
    let retry = request(
        &app,
        "POST",
        &format!(
            "{path}/executions/{}/retry",
            failure["id"].as_str().unwrap()
        ),
        Some(&owner),
        Some(json!({"mode":"current_saved"})),
        StatusCode::OK,
    )
    .await;
    let trace = Uuid::parse_str(retry["trace_id"].as_str().unwrap()).unwrap();
    let target_flow = Uuid::parse_str(&id).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut terminal_output = None;
        loop {
            match events.recv().await.unwrap() {
                EngineEvent::NodeCompleted {
                    flow_id,
                    output_preview,
                    ..
                } if flow_id == target_flow => {
                    terminal_output = output_preview;
                }
                EngineEvent::FlowCompleted { trace_id, .. } if trace == trace_id => {
                    break terminal_output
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
    assert_eq!(result, json!([rows[0], rows[3]]));
    assert_eq!(
        terminal(&app, &path, &owner, &retry["trace_id"]).await["status"],
        "completed"
    );
    let after = history(&app, &path, &owner).await;
    assert_eq!(after.len(), 2);
    assert!(
        after.contains(&failure),
        "do not rewrite or erase the original failure"
    );

    // Same filter still succeeds on a separate workflow receiving an array directly.
    let good = workflow(
        &app,
        &owner,
        vec![
            node(
                "fixture-source",
                "function",
                "Array input",
                json!({"outputValue":rows}),
            ),
            filter,
        ],
        vec![edge("fixture-source", "fixture-filter")],
    )
    .await;
    let good_path = format!("/api/v1/flows/{good}");
    let regression = request(
        &app,
        "POST",
        &format!("{good_path}/start"),
        Some(&owner),
        None,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        terminal(&app, &good_path, &owner, &regression["trace_id"]).await["status"],
        "completed"
    );
    let stable = request(
        &app,
        "POST",
        &format!("/hook/{published}/keep-live"),
        None,
        Some(json!({"marker":"left-alone"})),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(stable["body"], json!({"marker":"left-alone"}));
    assert_eq!(model.calls.lock().unwrap().len(), 4);
}
