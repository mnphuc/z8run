//! Connectivity check for one opt-in, saved, credential-free HTTP Request node.
//! This does not compile, deploy or run the graph.

use std::{
    collections::HashSet,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, State},
    http::{Method, StatusCode},
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;
use z8run_core::egress::{EgressClient, EgressPolicy};

use crate::{auth::Claims, error::ApiError, state::AppState};

const MAX_URL_LEN: usize = 2_048;
const MAX_TARGETS: usize = 32;
const TIMEOUT_MS: u64 = 5_000;

pub(crate) struct HttpPreview {
    allowed: HashSet<Url>,
    client: EgressClient,
    slots: Semaphore,
    last_start: Mutex<Option<Instant>>,
    #[cfg(test)]
    test_destination: Option<Url>,
}

impl HttpPreview {
    pub(crate) fn from_env() -> Option<Self> {
        let configured = std::env::var("Z8_HTTP_NODE_TEST_URLS").ok()?;
        match Self::from_config(&configured) {
            Ok(value) => value,
            Err(_) => {
                // Configuration could contain unexpected sensitive URLs.
                tracing::warn!("Invalid Z8_HTTP_NODE_TEST_URLS; HTTP node preview disabled");
                None
            }
        }
    }

    fn from_config(configured: &str) -> Result<Option<Self>, ApiError> {
        if configured.trim().is_empty() {
            return Ok(None);
        }
        let mut allowed = HashSet::new();
        for (i, entry) in configured.split(',').enumerate() {
            if i >= MAX_TARGETS {
                return Err(ApiError::bad_request("Too many HTTP preview URLs"));
            }
            allowed.insert(literal_url(entry.trim())?);
        }
        // Never inherit private-range exceptions or proxy settings from workflows.
        Ok(Some(Self {
            allowed,
            client: EgressClient::single_request(EgressPolicy::strict("")),
            slots: Semaphore::new(2),
            last_start: Mutex::new(None),
            #[cfg(test)]
            test_destination: None,
        }))
    }

    async fn check(&self, target: Target) -> Result<PreviewResult, ApiError> {
        if !self.allowed.contains(&target.url) {
            return Err(error(
                StatusCode::FORBIDDEN,
                "This URL is not approved for HTTP node testing",
            ));
        }
        let _permit = self.slots.try_acquire().map_err(|_| {
            error(
                StatusCode::TOO_MANY_REQUESTS,
                "HTTP node testing is busy; try again shortly",
            )
        })?;
        let now = Instant::now();
        {
            let mut last = self
                .last_start
                .lock()
                .map_err(|_| ApiError::internal("HTTP preview rate limiter unavailable"))?;
            if last.is_some_and(|start| now.duration_since(start) < Duration::from_secs(1)) {
                return Err(error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Wait a second before testing again",
                ));
            }
            *last = Some(now);
        }
        #[cfg(test)]
        let target = Target {
            url: self.test_destination.clone().unwrap_or(target.url),
            ..target
        };

        probe(&self.client, target).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewInput {
    node_id: String,
    expected_url: String,
    expected_method: String,
    confirm: bool,
}

#[derive(Serialize)]
pub(crate) struct PreviewResult {
    status: u16,
    elapsed_ms: u64,
}

struct Target {
    method: Method,
    url: Url,
    timeout_ms: u64,
}

fn error(status: StatusCode, message: &str) -> ApiError {
    ApiError {
        status,
        message: message.into(),
    }
}

fn literal_url(text: &str) -> Result<Url, ApiError> {
    let unsupported = || {
        ApiError::bad_request(
        "Use a literal HTTPS URL with a hostname, standard port, and no credentials, query, fragment, or expression",
    )
    };
    if text.is_empty()
        || text.len() > MAX_URL_LEN
        || text.trim() != text
        || text.chars().any(char::is_whitespace)
        || text.contains(['{', '}', '\\'])
    {
        return Err(unsupported());
    }
    let authority = text
        .strip_prefix("https://")
        .and_then(|suffix| suffix.split('/').next())
        .ok_or_else(unsupported)?;
    if authority.is_empty() || authority.contains('@') {
        return Err(unsupported());
    }
    let url = Url::parse(text).map_err(|_| unsupported())?;
    if url.scheme() != "https"
        || !url.domain().is_some_and(|value| value.contains('.'))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(unsupported());
    }
    Ok(url)
}

fn select_target(canvas: &Value, input: &PreviewInput) -> Result<Target, ApiError> {
    if !input.confirm {
        return Err(ApiError::bad_request(
            "Confirm the real HTTP request before testing",
        ));
    }
    if input.node_id.is_empty() || input.node_id.len() > 128 {
        return Err(ApiError::bad_request("Invalid node ID"));
    }
    let mut matches = canvas
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["id"].as_str() == Some(input.node_id.as_str()));
    let Some(node) = matches.next() else {
        return Err(ApiError::not_found("Saved node not found"));
    };
    if matches.next().is_some() {
        return Err(ApiError::conflict("Node identifiers must be unique"));
    }
    let data = &node["data"];
    if data["type"].as_str().or_else(|| data["nodeType"].as_str()) != Some("http-request") {
        return Err(ApiError::bad_request(
            "Only saved HTTP Request nodes can be tested",
        ));
    }
    let cfg = &data["config"];
    let saved_url = cfg["url"]
        .as_str()
        .ok_or_else(|| ApiError::bad_request("Save a URL on this node first"))?;
    let saved_method = cfg["method"]
        .as_str()
        .ok_or_else(|| ApiError::bad_request("Choose GET or HEAD and save first"))?;
    let method = match saved_method {
        v if v.eq_ignore_ascii_case("GET") => Method::GET,
        v if v.eq_ignore_ascii_case("HEAD") => Method::HEAD,
        _ => {
            return Err(ApiError::bad_request(
                "HTTP node testing only supports GET or HEAD",
            ))
        }
    };
    if input.expected_method != method.as_str() || input.expected_url != saved_url {
        return Err(ApiError::conflict(
            "Saved HTTP node changed; reload and confirm again",
        ));
    }
    let headers = &cfg["headers"];
    let auth = &cfg["auth"];
    if !(headers.is_null() || headers.as_object().is_some_and(|map| map.is_empty()))
        || !(auth.is_null() || *auth == serde_json::json!({"type":"none"}))
        || !cfg["pagination"].is_null()
    {
        return Err(ApiError::bad_request(
            "HTTP node testing does not send custom headers, credentials, or paginated requests",
        ));
    }
    let timeout_ms = cfg["timeout"].as_u64().unwrap_or(TIMEOUT_MS);
    Ok(Target {
        method,
        url: literal_url(saved_url)?,
        timeout_ms: timeout_ms.clamp(1, TIMEOUT_MS),
    })
}

async fn probe(client: &EgressClient, target: Target) -> Result<PreviewResult, ApiError> {
    let start = Instant::now();
    let response = client
        .request(target.method, target.url.as_str())
        .map_err(|_| {
            error(
                StatusCode::FORBIDDEN,
                "Destination blocked by outbound network policy",
            )
        })?
        .timeout(Duration::from_millis(target.timeout_ms))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                error(StatusCode::GATEWAY_TIMEOUT, "The HTTP request timed out")
            } else {
                error(
                    StatusCode::BAD_GATEWAY,
                    "Could not connect to the approved endpoint",
                )
            }
        })?;
    // Connectivity only: do not read or expose upstream body, headers or redirect destination.
    Ok(PreviewResult {
        status: response.status().as_u16(),
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

pub(crate) async fn check_saved_node(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    Path(flow_id): Path<Uuid>,
    Json(input): Json<PreviewInput>,
) -> Result<Json<PreviewResult>, ApiError> {
    let flow = state.storage.get_flow_for_user(flow_id, claims.sub).await?;
    let feature = state.http_preview.as_ref().ok_or_else(|| {
        error(
            StatusCode::FORBIDDEN,
            "HTTP node testing is not enabled on this server",
        )
    })?;
    let target = select_target(&flow.metadata.positions["canvas_nodes"], &input)?;
    feature.check(target).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::routing::get;
    use axum::Router;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    use z8run_storage::{credential_vault::SqliteCredentialVault, sqlite::SqliteStorage};

    const APPROVED: &str = "https://api.example.test/status";
    fn input() -> PreviewInput {
        PreviewInput {
            node_id: "request".into(),
            expected_method: "GET".into(),
            expected_url: APPROVED.into(),
            confirm: true,
        }
    }
    fn canvas(config: Value) -> Value {
        json!([{ "id":"request", "data":{ "type":"http-request", "config": config } }])
    }

    #[test]
    fn only_exact_literal_approved_https_and_bounded_credential_free_configs() {
        for unsafe_url in [
            "http://example.test/a",
            "https://127.0.0.1/",
            "https://api.example.test:444/status",
            "https://name@api.example.test/status",
            "https://api.example.test/status?q=some",
            "https://api.example.test/status#f",
            "https://api.example.test/{id}",
        ] {
            assert!(literal_url(unsafe_url).is_err(), "{unsafe_url}");
        }
        assert!(HttpPreview::from_config("")
            .unwrap_or_else(|e| panic!("{}", e.message))
            .is_none());
        assert!(HttpPreview::from_config("https://api.example.test/status,broken").is_err());
        let mut cfg = json!({"url":APPROVED,"method":"GET","timeout":99999,"headers":{}});
        assert_eq!(
            select_target(&canvas(cfg.clone()), &input())
                .unwrap_or_else(|e| panic!("{}", e.message))
                .timeout_ms,
            5000
        );
        for (key, value) in [
            ("headers", json!({"Authorization":"private"})),
            ("auth", json!({"type":"bearer","token":"vault:example"})),
            ("pagination", json!({})),
            ("method", json!("POST")),
        ] {
            let mut changed = cfg.clone();
            changed[key] = value;
            assert!(select_target(&canvas(changed), &input()).is_err());
        }
        cfg["method"] = json!("HEAD");
        assert!(select_target(&canvas(cfg), &input()).is_err());
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value, Option<String>) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(cookie) = cookie {
            req = req.header("cookie", cookie);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let cookie = res
            .headers()
            .get("set-cookie")
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned());
        let status = res.status();
        let bytes = to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            cookie,
        )
    }

    #[tokio::test]
    async fn protected_preview_contact_once_no_redirect_or_execution() {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let backend = Router::new()
            .route(
                "/one",
                get(move |headers: axum::http::HeaderMap| async move {
                    assert!(!headers.contains_key("authorization"));
                    assert!(!headers.contains_key("cookie"));
                    seen.fetch_add(1, Ordering::Relaxed);
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(axum::http::header::LOCATION, "/second")],
                        "fixture-body-must-not-be-returned",
                    )
                }),
            )
            .route(
                "/second",
                get(|| async {
                    panic!("Preview followed a redirect");
                }),
            );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let worker = tokio::spawn(async move {
            axum::serve(socket, backend).await.unwrap();
        });

        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let storage = Arc::new(SqliteStorage::from_pool(pool.clone()));
        storage.migrate().await.unwrap();
        let vault = Arc::new(SqliteCredentialVault::new(
            pool,
            &Uuid::new_v4().to_string(),
        ));
        let mut state = AppState::new(
            storage.clone(),
            storage.clone(),
            storage,
            vault,
            Uuid::new_v4().to_string(),
            0,
        );
        let mut gate = HttpPreview::from_config(APPROVED)
            .unwrap_or_else(|e| panic!("{}", e.message))
            .unwrap();
        gate.client = EgressClient::single_request(EgressPolicy::strict("127.0.0.1"));
        gate.test_destination = Some(format!("http://{addr}/one").parse().unwrap());
        state.http_preview = Some(gate);
        let app = crate::build_router(Arc::new(state));

        let login = |name| {
            call(
                &app,
                "POST",
                "/auth/register",
                None,
                json!({
                    "username":name,
                    "email":format!("{name}@example.test"),
                    "password": format!("Fixture-{}", Uuid::new_v4()),
                }),
            )
        };
        let (s, _, cookie) = login("preview_owner").await;
        assert_eq!(s, StatusCode::OK);
        let owner = cookie.as_deref();
        let (s, _, stranger_cookie) = login("preview_other").await;
        assert_eq!(s, StatusCode::OK);

        let (s, flow, _) = call(
            &app,
            "POST",
            "/api/v1/flows",
            owner,
            json!({"name":"HTTP preview fixture"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let route = format!("/api/v1/flows/{}", flow["id"].as_str().unwrap());
        let endpoint = format!("{route}/http-preview");
        let test = json!({"node_id":"request","expected_method":"GET","expected_url":APPROVED,"confirm":true});
        let save = |url| {
            json!({
                "canvas_nodes":canvas(json!({"method":"GET","url":url,"headers":{},"bodyPath":"req.body"})), "canvas_edges":[]
            })
        };
        assert_eq!(
            call(
                &app,
                "PUT",
                &route,
                owner,
                save("https://api.example.test/other")
            )
            .await
            .0,
            200
        );
        let mut changed = test.clone();
        changed["expected_url"] = json!("https://api.example.test/other");
        assert_eq!(call(&app, "POST", &endpoint, owner, changed).await.0, 403);
        assert_eq!(
            call(&app, "POST", &endpoint, owner, test.clone()).await.0,
            409
        );
        assert_eq!(
            call(&app, "PUT", &route, owner, save(APPROVED)).await.0,
            200
        );
        assert_eq!(
            call(&app, "POST", &endpoint, None, test.clone()).await.0,
            401
        );
        assert_eq!(
            call(
                &app,
                "POST",
                &endpoint,
                stranger_cookie.as_deref(),
                test.clone()
            )
            .await
            .0,
            404
        );
        let mut unconfirmed = test.clone();
        unconfirmed["confirm"] = json!(false);
        assert_eq!(
            call(&app, "POST", &endpoint, owner, unconfirmed).await.0,
            400
        );
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let (s, reply, _) = call(&app, "POST", &endpoint, owner, test.clone()).await;
        assert_eq!(s, 200);
        assert_eq!(reply.as_object().unwrap().len(), 2);
        assert_eq!(reply["status"], 307);
        assert!(reply["elapsed_ms"].is_number());
        assert_eq!(call(&app, "POST", &endpoint, owner, test).await.0, 429);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        let (_, history, _) = call(
            &app,
            "GET",
            &format!("{route}/executions"),
            owner,
            Value::Null,
        )
        .await;
        assert_eq!(history["executions"], json!([]));
        worker.abort();
    }
}
