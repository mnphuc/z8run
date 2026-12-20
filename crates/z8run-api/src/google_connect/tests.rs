use super::*;
use axum::body::{to_bytes, Body};
use axum::http::Request as HttpTestRequest;
use std::collections::BTreeMap;
use tower::ServiceExt;
use z8run_core::{
    engine::{NodeExecutor, NodeExecutorFactory},
    error::Z8Result,
    message::FlowMessage,
};
use z8run_storage::{
    credential_vault::SqliteCredentialVault, job_queue::SqliteJobQueue, sqlite::SqliteStorage,
};

const APP_ORIGIN: &str = "https://z8run.example.test";
const REDIRECT: &str = "https://z8run.example.test/api/v1/google-connect/callback";
const TOKEN: &str = "mock_google_session_access";
const REFRESH: &str = "mock_refresh_must_not_be_kept";

#[derive(Default)]
struct MockExchange(Mutex<Vec<BTreeMap<String, String>>>);

#[async_trait::async_trait]
impl Exchange for MockExchange {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, ExchangeError> {
        assert_eq!(request.uri().to_string(), TOKEN_URL);
        assert_eq!(request.method(), Method::POST);
        assert!(request.headers().get(header::AUTHORIZATION).is_none());
        let form: BTreeMap<_, _> = url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect();
        assert_eq!(form["client_id"], "fixture-oauth-client");
        assert_eq!(form["client_secret"], "fixture-oauth-secret");
        assert_eq!(form["redirect_uri"], REDIRECT);
        assert_eq!(form["grant_type"], "authorization_code");
        assert!(!form.contains_key("refresh_token"));
        let mut response = json!({
            "access_token":TOKEN, "expires_in":3600,
            "token_type":"Bearer", "scope":SHEETS_SCOPE,
            "refresh_token":REFRESH,
        });
        match form["code"].as_str() {
            "overbroad-scope" => {
                response["scope"] = json!(format!("{SHEETS_SCOPE} {CALENDAR_SCOPE}"))
            }
            "calendar-token" => response["scope"] = json!(CALENDAR_SCOPE),
            "missing-scope" => {
                response.as_object_mut().unwrap().remove("scope");
            }
            _ => (),
        }
        self.0.lock().unwrap().push(form);
        Ok(axum::http::Response::builder()
            .status(200)
            .header(header::CONTENT_TYPE, "application/json")
            .body(response.to_string().into_bytes())
            .unwrap())
    }
}

#[derive(Default)]
struct CapturingSheets(Mutex<Vec<Value>>);

struct FixtureSheets;
#[async_trait::async_trait]
impl NodeExecutor for FixtureSheets {
    async fn configure(&mut self, _config: Value) -> Z8Result<()> {
        Ok(())
    }
    async fn validate(&self) -> Z8Result<()> {
        Ok(())
    }

    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        Ok(vec![msg.derive(
            msg.source_node,
            "output",
            json!({"values":[["fixture"]] }),
        )])
    }

    fn node_type(&self) -> &str {
        "google-sheets"
    }
}
#[async_trait::async_trait]
impl NodeExecutorFactory for CapturingSheets {
    async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
        self.0.lock().unwrap().push(config);
        Ok(Box::new(FixtureSheets))
    }

    fn node_type(&self) -> &str {
        "google-sheets"
    }
}

fn mock_connect(mock: Arc<MockExchange>) -> GoogleConnect {
    GoogleConnect::new(
        "fixture-oauth-client".into(),
        "fixture-oauth-secret".into(),
        REDIRECT,
        mock,
    )
    .unwrap()
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
    data: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = HttpTestRequest::builder().method(method).uri(path);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    let request = if let Some(data) = data {
        request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(data.to_string()))
            .unwrap()
    } else {
        request.body(Body::empty()).unwrap()
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (parts.status, parts.headers, json)
}

async fn session(app: &Router, name: &str) -> String {
    let (status, headers, _) = request(app, "POST", "/auth/register", None, None,
        Some(json!({"email":format!("{name}@example.test"),"username":name,"password":"Fixturepass123!"}))).await;
    assert_eq!(status, StatusCode::OK);
    headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn query(url: &str) -> BTreeMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

async fn begin_flow(app: &Router, cookie: &str) -> BTreeMap<String, String> {
    let (status, headers, body) = request(
        app,
        "POST",
        "/api/v1/google-connect/start",
        Some(cookie),
        Some(APP_ORIGIN),
        Some(json!({"capability":"sheets_read"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let raw = body["authorization_url"].as_str().unwrap();
    assert!(raw.starts_with(AUTHORIZE_URL));
    assert!(!raw.contains("fixture-oauth-secret"));
    let params = query(raw);
    assert_eq!(params["redirect_uri"], REDIRECT);
    assert_eq!(params["scope"], SHEETS_SCOPE);
    assert_eq!(params["access_type"], "online");
    assert_eq!(params["include_granted_scopes"], "false");
    assert_eq!(params["code_challenge_method"], "S256");
    params
}

#[test]
fn exact_configuration_and_session_bound_expiry_are_enforced() {
    let transport = Arc::new(MockExchange::default());
    for malformed in [
        "http://z8run.example.test/api/v1/google-connect/callback",
        "https://user:password@z8run.example.test/api/v1/google-connect/callback",
        "https://z8run.example.test/api/v1/google-connect/callback?return=bad",
        "https://z8run.example.test/api/v1/google-connect/callback#bad",
        "https://z8run.example.test/api/v1/google-connect/callback/",
    ] {
        assert!(
            GoogleConnect::new("id".into(), "fixture".into(), malformed, transport.clone())
                .is_err()
        );
    }
    let connect = mock_connect(transport);
    let who = Session {
        owner: Uuid::now_v7(),
        cookie_hash: hash("fixture-cookie"),
    };
    let params = query(
        connect
            .start(who.clone(), Capability::SheetsRead)
            .ok()
            .unwrap()
            .as_str(),
    );
    let nonce = &params["state"];
    let other_cookie = Session {
        cookie_hash: hash("different-cookie"),
        ..who.clone()
    };
    assert!(connect.consume(&other_cookie, nonce).is_none());
    let mut entries = connect.entries();
    entries.pending.get_mut(&hash(nonce)).unwrap().expires = Instant::now();
    drop(entries);
    assert!(connect.consume(&who, nonce).is_none());
    for _ in 0..MAX_PENDING_OWNER {
        assert!(connect.start(who.clone(), Capability::SheetsRead).is_ok());
    }
    assert!(connect.start(who, Capability::SheetsRead).is_err());
}

#[tokio::test]
async fn calendar_grant_never_resolves_for_sheets_and_expires_without_refresh() {
    let mock = Arc::new(MockExchange::default());
    let connect = mock_connect(mock.clone());
    let session = Session {
        owner: Uuid::now_v7(),
        cookie_hash: hash("calendar-session"),
    };
    let url = connect
        .start(session.clone(), Capability::CalendarOwnedEventsRead)
        .ok()
        .unwrap();
    let query = query(url.as_str());
    assert_eq!(query["scope"], CALENDAR_SCOPE);
    let pending = connect.consume(&session, &query["state"]).unwrap();
    connect
        .exchange(pending, "calendar-token".into())
        .await
        .unwrap();
    let id = connect.list(session.owner).await.ok().unwrap()[0].id;
    assert_eq!(
        connect
            .bind_token(session.owner, id, Capability::CalendarOwnedEventsRead)
            .await
            .as_deref(),
        Some(TOKEN)
    );
    assert!(connect
        .bind_token(session.owner, id, Capability::SheetsRead)
        .await
        .is_none());
    connect.entries().grants.get_mut(&id).unwrap().expires = Instant::now();
    assert!(connect
        .bind_token(session.owner, id, Capability::CalendarOwnedEventsRead)
        .await
        .is_none());
    assert!(connect.list(session.owner).await.ok().unwrap().is_empty());
    assert_eq!(
        mock.0.lock().unwrap().len(),
        1,
        "expiry did not call Google again"
    );
}

#[tokio::test]
async fn browser_consent_and_manual_scoped_execution_without_token_leaks() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let storage = Arc::new(SqliteStorage::from_pool(pool.clone()));
    storage.migrate().await.unwrap();
    let mock = Arc::new(MockExchange::default());
    let sheets = Arc::new(CapturingSheets::default());
    let mut app_state = AppState::new(
        storage.clone(),
        storage.clone(),
        storage,
        Arc::new(SqliteCredentialVault::new(pool.clone(), "vault-fixture")),
        "jwt-fixture".into(),
        0,
    )
    .with_job_queue(Arc::new(SqliteJobQueue(pool)));
    app_state.google_connect = Some(Arc::new(mock_connect(mock.clone())));
    app_state.engine.register_node_type(sheets.clone()).await;
    let state = Arc::new(app_state);
    let app = crate::build_router(state.clone());
    let alice = session(&app, "alicegoogle").await;
    let bob = session(&app, "bobgoogle").await;
    let start_path = "/api/v1/google-connect/start";
    assert_eq!(
        request(
            &app,
            "POST",
            start_path,
            Some(&alice),
            Some("https://wrong.invalid"),
            Some(json!({"capability":"sheets_read"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    let first = begin_flow(&app, &alice).await;
    let uri = format!("{CALLBACK_PATH}?state={}&code=fixture-good", first["state"]);
    assert_eq!(
        request(&app, "GET", &uri, None, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&app, "GET", &uri, Some(&bob), None, None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(mock.0.lock().unwrap().is_empty());

    let (status, headers, body) = request(&app, "GET", &uri, Some(&alice), None, None).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers[header::LOCATION], "/vault?google_connect=connected");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
    assert!(!headers.contains_key(header::SET_COOKIE));
    assert_eq!(body, Value::Null);
    assert_eq!(
        request(&app, "GET", &uri, Some(&alice), None, None).await.0,
        StatusCode::BAD_REQUEST
    );
    let verifier = mock.0.lock().unwrap()[0]["code_verifier"].clone();
    assert_eq!(
        PkceCodeChallenge::from_code_verifier_sha256(&PkceCodeVerifier::new(verifier)).as_str(),
        first["code_challenge"]
    );
    assert_eq!(mock.0.lock().unwrap().len(), 1);

    for code in ["overbroad-scope", "missing-scope"] {
        let next = begin_flow(&app, &alice).await;
        let path = format!("{CALLBACK_PATH}?state={}&code={code}", next["state"]);
        let reply = request(&app, "GET", &path, Some(&alice), None, None).await;
        assert_eq!(reply.1[header::LOCATION], "/vault?google_connect=failed");
    }
    let next = begin_flow(&app, &alice).await;
    let path = format!(
        "{CALLBACK_PATH}?state={}&error=access_denied",
        next["state"]
    );
    let reply = request(&app, "GET", &path, Some(&alice), None, None).await;
    assert_eq!(reply.1[header::LOCATION], "/vault?google_connect=denied");
    assert_eq!(
        request(&app, "GET", &path, Some(&alice), None, None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(mock.0.lock().unwrap().len(), 3);

    let list_path = "/api/v1/google-connect";
    let list = request(&app, "GET", list_path, Some(&alice), None, None)
        .await
        .2;
    assert_eq!(list["connections"].as_array().unwrap().len(), 1);
    let id = list["connections"][0]["id"].as_str().unwrap();
    assert_eq!(list["connections"][0]["capability"], "sheets_read");
    assert!(!list.to_string().contains(TOKEN) && !list.to_string().contains(REFRESH));
    assert_eq!(
        request(&app, "GET", list_path, Some(&bob), None, None)
            .await
            .2["connections"],
        json!([])
    );

    let save = async |cookie: &str, kind: &str| {
        let (_, _, created) = request(
            &app,
            "POST",
            "/api/v1/flows",
            Some(cookie),
            None,
            Some(json!({"name":"fixture consent flow"})),
        )
        .await;
        let flow = created["id"].as_str().unwrap();
        let path = format!("/api/v1/flows/{flow}");
        let body = json!({"canvas_nodes":[{"id":"node","data":{"type":kind,"config":{
            "spreadsheetId":"fixture_sheet","range":"A1:A1","connectionId":id,"token":""
        }}}],"canvas_edges":[]});
        assert_eq!(
            request(&app, "PUT", &path, Some(cookie), None, Some(body.clone()))
                .await
                .0,
            StatusCode::OK
        );
        let mut invalid = body;
        invalid["canvas_nodes"][0]["data"]["config"]["token"] = "vault:also-selected".into();
        assert_eq!(
            request(&app, "PUT", &path, Some(cookie), None, Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        path
    };
    let good = save(&alice, "google-sheets").await;
    let wrong_capability = save(&alice, "google-calendar").await;
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{wrong_capability}/start"),
            Some(&alice),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let foreign = save(&bob, "google-sheets").await;
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{foreign}/start"),
            Some(&bob),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let exported = request(
        &app,
        "GET",
        &format!("{good}/export"),
        Some(&alice),
        None,
        None,
    )
    .await
    .2;
    assert_eq!(
        exported["flow"]["canvas_nodes"][0]["data"]["config"]["connectionId"],
        id
    );
    assert!(!exported.to_string().contains(TOKEN) && !exported.to_string().contains(REFRESH));
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{good}/jobs"),
            Some(&alice),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );

    let hook_parent = save(&alice, "google-sheets").await;
    let stored = request(&app, "GET", &hook_parent, Some(&alice), None, None)
        .await
        .2["canvas_nodes"]
        .clone();
    let mut nodes = stored.as_array().unwrap().clone();
    nodes.push(json!({"id":"input","data":{"type":"webhook-trigger","config":{"method":"POST","path":"/sheets"}}}));
    assert_eq!(
        request(
            &app,
            "PUT",
            &hook_parent,
            Some(&alice),
            None,
            Some(json!({"canvas_nodes":nodes,"canvas_edges":[{"source":"input","target":"node"}]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{hook_parent}/start"),
            Some(&alice),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert!(sheets.0.lock().unwrap().is_empty());

    // Managed Google authorization never becomes part of a pinned retry snapshot.
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{good}/start?capture_retry_revision=true"),
            Some(&alice),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert!(sheets.0.lock().unwrap().is_empty());

    let (status, _, started) = request(
        &app,
        "POST",
        &format!("{good}/start"),
        Some(&alice),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert!(!started.to_string().contains(TOKEN));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !sheets.0.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let configs = sheets.0.lock().unwrap();
    assert_eq!(configs[0]["token"], TOKEN);
    assert!(configs[0].get(CONNECTION_FIELD).is_none());
    drop(configs);
    let path = format!("{list_path}/{id}");
    assert_eq!(
        request(&app, "DELETE", &path, Some(&bob), Some(APP_ORIGIN), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(&app, "DELETE", &path, Some(&alice), Some(APP_ORIGIN), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(
            &app,
            "POST",
            &format!("{good}/start"),
            Some(&alice),
            None,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(mock.0.lock().unwrap().len(), 3, "disconnect was local only");
}

#[tokio::test]
async fn durable_consent_reopens_without_refresh_and_wrong_key_disables_new_authorization() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let storage = Arc::new(SqliteStorage::from_pool(pool.clone()));
    storage.migrate().await.unwrap();
    let mock = Arc::new(MockExchange::default());
    let sheets = Arc::new(CapturingSheets::default());
    let key = [0x42; 32];
    assert_eq!(&*decode_storage_key(&STANDARD.encode(key)).unwrap(), &key);
    assert!(decode_storage_key("not-a-valid-key").is_err());

    let open = async |key: &[u8; 32]| {
        let mut manager = mock_connect(mock.clone());
        let slot = Box::new(OnceLock::new());
        if let Ok(store) = GoogleGrantStore::sqlite(pool.clone(), key).await {
            assert!(slot.set(store).is_ok());
        }
        manager.grant_mode = GrantMode::Durable(slot);
        let mut state = AppState::new(
            storage.clone(),
            storage.clone(),
            storage.clone(),
            Arc::new(SqliteCredentialVault::new(pool.clone(), "fixture-vault")),
            "fixture-durable-jwt".into(),
            0,
        );
        state.google_connect = Some(Arc::new(manager));
        state.engine.register_node_type(sheets.clone()).await;
        crate::build_router(Arc::new(state))
    };
    let app = open(&key).await;
    let cookie = session(&app, "durableowner").await;
    let first = begin_flow(&app, &cookie).await;
    let callback = format!("{CALLBACK_PATH}?state={}&code=fixture-good", first["state"]);
    assert_eq!(
        request(&app, "GET", &callback, Some(&cookie), None, None)
            .await
            .1[header::LOCATION],
        "/vault?google_connect=connected"
    );
    let before = request(
        &app,
        "GET",
        "/api/v1/google-connect",
        Some(&cookie),
        None,
        None,
    )
    .await
    .2;
    assert_eq!(before["storage"], "durable");
    let id = before["connections"][0]["id"].as_str().unwrap();
    assert!(!before.to_string().contains(TOKEN) && !before.to_string().contains(REFRESH));
    let disposable_pending = begin_flow(&app, &cookie).await;
    drop(app);

    let wrong_key = [0x43; 32];
    let wrong = open(&wrong_key).await;
    let wrong_list = request(
        &wrong,
        "GET",
        "/api/v1/google-connect",
        Some(&cookie),
        None,
        None,
    )
    .await
    .2;
    assert_eq!(wrong_list["enabled"], false);
    assert_eq!(
        request(
            &wrong,
            "POST",
            "/api/v1/google-connect/start",
            Some(&cookie),
            Some(APP_ORIGIN),
            Some(json!({"capability":"sheets_read"}))
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(wrong);

    let reopened = open(&key).await;
    let pending_query = format!(
        "{CALLBACK_PATH}?state={}&code=fixture-good",
        disposable_pending["state"]
    );
    assert_eq!(
        request(&reopened, "GET", &pending_query, Some(&cookie), None, None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let list = request(
        &reopened,
        "GET",
        "/api/v1/google-connect",
        Some(&cookie),
        None,
        None,
    )
    .await
    .2;
    assert_eq!(list, before);
    assert_eq!(mock.0.lock().unwrap().len(), 1);

    let (status, _, created) = request(
        &reopened,
        "POST",
        "/api/v1/flows",
        Some(&cookie),
        None,
        Some(json!({"name":"use durable grant"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let flow = format!("/api/v1/flows/{}", created["id"].as_str().unwrap());
    let save = json!({"canvas_nodes":[{"id":"sheets","data":{"type":"google-sheets",
        "config":{"spreadsheetId":"fixture_sheet","range":"A1","connectionId":id,"token":""}}}],"canvas_edges":[]});
    assert_eq!(
        request(&reopened, "PUT", &flow, Some(&cookie), None, Some(save))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &reopened,
            "POST",
            &format!("{flow}/start"),
            Some(&cookie),
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if !sheets.0.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(sheets.0.lock().unwrap()[0]["token"], TOKEN);
    assert_eq!(
        mock.0.lock().unwrap().len(),
        1,
        "Start did not exchange or refresh a grant"
    );

    let next = begin_flow(&reopened, &cookie).await;
    let next_callback = format!("{CALLBACK_PATH}?state={}&code=fixture-good", next["state"]);
    assert_eq!(
        request(&reopened, "GET", &next_callback, Some(&cookie), None, None)
            .await
            .1[header::LOCATION],
        "/vault?google_connect=connected"
    );
    let later = request(
        &reopened,
        "GET",
        "/api/v1/google-connect",
        Some(&cookie),
        None,
        None,
    )
    .await
    .2;
    let ids: Vec<_> = later["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|grant| grant["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&id));
    assert_ne!(ids[0], ids[1]);
}
