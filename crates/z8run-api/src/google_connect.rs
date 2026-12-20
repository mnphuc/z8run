//! Short-lived browser Google consent, in memory or encrypted at rest in a purpose-bound store.
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use oauth2::{
    basic::{BasicClient, BasicTokenResponse, BasicTokenType},
    AccessToken, AsyncHttpClient, AuthType, AuthUrl, AuthorizationCode, ClientId, ClientSecret,
    CsrfToken, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse, TokenUrl,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;
use uuid::Uuid;
use z8run_core::egress::{EgressClient, EgressPolicy};
use z8run_core::flow::Flow;

use crate::{
    auth::{self, Claims},
    error::ApiError,
    state::AppState,
};
use z8run_storage::{
    google_grants::{valid_online_token, GoogleGrantMetadata, GoogleGrantScope, GoogleGrantStore},
    repository::FlowRepository,
};
use zeroize::Zeroizing;

pub(crate) const CALLBACK_PATH: &str = "/api/v1/google-connect/callback";
const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SHEETS_SCOPE: &str = "https://www.googleapis.com/auth/spreadsheets.readonly";
const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events.owned.readonly";
const PENDING_AGE: Duration = Duration::from_secs(300);
const MAX_GRANT_AGE: Duration = Duration::from_secs(3600);
const MAX_PENDING_GLOBAL: usize = 256;
const MAX_PENDING_OWNER: usize = 4;
const MAX_GRANTS_GLOBAL: usize = 256;
const MAX_GRANTS_OWNER: usize = 8;
const MAX_TOKEN_BODY: usize = 16 * 1024;
const CONNECTION_FIELD: &str = "connectionId";

type Client = BasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;
type Digest32 = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Capability {
    SheetsRead,
    CalendarOwnedEventsRead,
}

impl Capability {
    fn scope(self) -> &'static str {
        match self {
            Self::SheetsRead => SHEETS_SCOPE,
            Self::CalendarOwnedEventsRead => CALENDAR_SCOPE,
        }
    }

    fn durable(self) -> GoogleGrantScope {
        match self {
            Self::SheetsRead => GoogleGrantScope::SheetsRead,
            Self::CalendarOwnedEventsRead => GoogleGrantScope::CalendarOwnedEventsRead,
        }
    }

    fn from_durable(scope: GoogleGrantScope) -> Self {
        match scope {
            GoogleGrantScope::SheetsRead => Self::SheetsRead,
            GoogleGrantScope::CalendarOwnedEventsRead => Self::CalendarOwnedEventsRead,
        }
    }

    fn for_node(kind: &str) -> Option<Self> {
        match kind {
            "google-sheets" => Some(Self::SheetsRead),
            "google-calendar" => Some(Self::CalendarOwnedEventsRead),
            _ => None,
        }
    }
}

/// No raw provider errors ever cross the connector boundary.
#[derive(Debug, thiserror::Error)]
#[error("Google token exchange failed")]
struct ExchangeError;

#[async_trait::async_trait]
trait Exchange: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, ExchangeError>;
}

struct LibraryExchange(Arc<dyn Exchange>);

impl<'call> AsyncHttpClient<'call> for LibraryExchange {
    type Error = ExchangeError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, ExchangeError>> + Send + 'call>>;

    fn call(&'call self, request: HttpRequest) -> Self::Future {
        self.0.send(request)
    }
}

struct FixedExchange {
    client: EgressClient,
}

#[async_trait::async_trait]
impl Exchange for FixedExchange {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, ExchangeError> {
        if request.method() != Method::POST || request.uri().to_string() != TOKEN_URL {
            return Err(ExchangeError);
        }
        let (parts, body) = request.into_parts();
        let response = self
            .client
            .request(parts.method, TOKEN_URL)
            .map_err(|_| ExchangeError)?
            .headers(parts.headers)
            .body(body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| ExchangeError)?;
        if response.status().is_redirection() {
            return Err(ExchangeError);
        }
        let mut reply = axum::http::Response::builder().status(response.status());
        if let Some(content_type) = response.headers().get(header::CONTENT_TYPE) {
            reply = reply.header(header::CONTENT_TYPE, content_type);
        }
        let body = self
            .client
            .read_bytes_with_limit(response, MAX_TOKEN_BODY)
            .await
            .map_err(|_| ExchangeError)?;
        reply.body(body).map_err(|_| ExchangeError)
    }
}

#[derive(Clone)]
struct Session {
    owner: Uuid,
    cookie_hash: Digest32,
}

struct Pending {
    session: Session,
    capability: Capability,
    verifier: PkceCodeVerifier,
    expires: Instant,
}

#[derive(Clone, Serialize)]
struct ConnectionSummary {
    id: Uuid,
    capability: Capability,
    expires_at: chrono::DateTime<chrono::Utc>,
}

struct Grant {
    metadata: ConnectionSummary,
    owner: Uuid,
    expires: Instant,
    token: AccessToken,
}

#[derive(Default)]
struct Entries {
    pending: HashMap<Digest32, Pending>,
    grants: HashMap<Uuid, Grant>,
}

impl Entries {
    fn prune(&mut self, now: Instant) {
        self.pending.retain(|_, pending| pending.expires > now);
        self.grants.retain(|_, grant| grant.expires > now);
    }
}

// A required durable deployment cannot accidentally fall back to memory.
enum GrantMode {
    Volatile,
    Durable(Box<OnceLock<GoogleGrantStore>>),
}

impl GrantMode {
    fn ready(&self) -> bool {
        match self {
            Self::Volatile => true,
            Self::Durable(store) => store.get().is_some(),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Volatile => "volatile",
            Self::Durable(_) => "durable",
        }
    }
}

fn decode_storage_key(raw: &str) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    if raw.len() != 44 {
        return Err("Google Connect key must be 32 random bytes in standard base64");
    }
    let bytes = Zeroizing::new(
        STANDARD
            .decode(raw)
            .map_err(|_| "invalid Google Connect storage key format")?,
    );
    let source: &[u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Google Connect key must contain 32 bytes")?;
    let mut key = Zeroizing::new([0; 32]);
    key.copy_from_slice(source);
    Ok(key)
}

fn durable_unavailable() -> ApiError {
    ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: "Google Connect storage is unavailable".into(),
    }
}

pub(crate) struct GoogleConnect {
    client: Client,
    origin: String,
    exchange: Arc<dyn Exchange>,
    entries: Mutex<Entries>,
    grant_mode: GrantMode,
}

struct ExpiresAt {
    timestamp: chrono::DateTime<chrono::Utc>,
    epoch: i64,
}

impl ExpiresAt {
    fn new(valid_for: Duration) -> Self {
        let timestamp = chrono::Utc::now() + chrono::Duration::seconds(valid_for.as_secs() as i64);
        Self {
            timestamp,
            epoch: timestamp.timestamp(),
        }
    }
}

fn hash(value: &str) -> Digest32 {
    Sha256::digest(value.as_bytes()).into()
}

impl GoogleConnect {
    fn new(
        id: String,
        secret: String,
        callback: &str,
        exchange: Arc<dyn Exchange>,
    ) -> Result<Self, &'static str> {
        let parsed = Url::parse(callback).map_err(|_| "invalid Google callback URL")?;
        if parsed.scheme() != "https"
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.path() != CALLBACK_PATH
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.as_str() != callback
        {
            return Err("Google callback must be the exact canonical HTTPS callback URL");
        }
        if id.is_empty()
            || id.len() > 256
            || !id.bytes().all(|b| b.is_ascii_graphic())
            || secret.is_empty()
            || secret.len() > 4096
            || !secret.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("invalid Google OAuth application credentials");
        }
        let client = BasicClient::new(ClientId::new(id))
            .set_client_secret(ClientSecret::new(secret))
            .set_auth_type(AuthType::RequestBody)
            .set_auth_uri(AuthUrl::new(AUTHORIZE_URL.into()).expect("constant Graph URL"))
            .set_token_uri(TokenUrl::new(TOKEN_URL.into()).expect("constant token URL"))
            .set_redirect_uri(
                RedirectUrl::new(callback.into()).map_err(|_| "invalid Google callback URL")?,
            );
        Ok(Self {
            client,
            origin: parsed.origin().ascii_serialization(),
            exchange,
            entries: Mutex::new(Entries::default()),
            grant_mode: GrantMode::Volatile,
        })
    }

    pub(crate) fn from_env() -> Result<Option<Self>, &'static str> {
        if std::env::var("Z8_GOOGLE_CONNECT_ENABLE").as_deref() != Ok("1") {
            return Ok(None);
        }
        if !auth::cookie_secure() {
            return Err("Google Connect requires Z8_COOKIE_SECURE=true");
        }
        let id =
            std::env::var("Z8_GOOGLE_CONNECT_CLIENT_ID").map_err(|_| "missing Google client ID")?;
        let secret = std::env::var("Z8_GOOGLE_CONNECT_CLIENT_SECRET")
            .map_err(|_| "missing Google client secret")?;
        let callback =
            std::env::var("Z8_GOOGLE_CONNECT_CALLBACK").map_err(|_| "missing Google callback")?;
        let exchange = Arc::new(FixedExchange {
            client: EgressClient::without_redirects(EgressPolicy::from_env()),
        });
        let mut connect = Self::new(id, secret, &callback, exchange)?;
        match std::env::var("Z8_GOOGLE_CONNECT_PERSIST") {
            Ok(value) if value == "1" => connect.grant_mode = GrantMode::Durable(Box::default()),
            Ok(value) if value == "0" => (),
            Err(std::env::VarError::NotPresent) => (),
            _ => return Err("Z8_GOOGLE_CONNECT_PERSIST must be 0 or 1"),
        }
        Ok(Some(connect))
    }

    async fn initialize_durable(&self, storage: &dyn FlowRepository) -> Result<(), &'static str> {
        let GrantMode::Durable(slot) = &self.grant_mode else {
            return Ok(());
        };
        let raw = Zeroizing::new(
            std::env::var("Z8_GOOGLE_CONNECT_STORAGE_KEY")
                .map_err(|_| "missing Google Connect operator storage key")?,
        );
        let key = decode_storage_key(&raw)?;
        let store = storage
            .open_google_grants(&key)
            .await
            .map_err(|_| "Google Connect store unavailable or operator key did not authenticate")?;
        slot.set(store)
            .map_err(|_| "Google Connect store already initialized")
    }

    pub(crate) fn spawn_maintenance(self: &Arc<Self>, storage: Arc<dyn FlowRepository>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            if let Some(connect) = weak.upgrade() {
                if let Err(reason) = connect.initialize_durable(storage.as_ref()).await {
                    tracing::warn!(reason, "Durable Google Connect remains disabled");
                }
            }
            drop(storage);
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(connect) = weak.upgrade() else {
                    break;
                };
                connect.entries().prune(Instant::now());
                if let GrantMode::Durable(slot) = &connect.grant_mode {
                    if let Some(store) = slot.get() {
                        let _ = store.prune().await;
                    }
                }
            }
        });
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, Entries> {
        self.entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn start(&self, session: Session, capability: Capability) -> Result<Url, ApiError> {
        if !self.grant_mode.ready() {
            return Err(durable_unavailable());
        }
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, nonce) = self
            .client
            .authorize_url(CsrfToken::new_random)
            .set_pkce_challenge(challenge)
            .add_scope(Scope::new(capability.scope().into()))
            .add_extra_param("access_type", "online")
            .add_extra_param("include_granted_scopes", "false")
            .url();
        let now = Instant::now();
        let mut entries = self.entries();
        entries.prune(now);
        if entries.pending.len() >= MAX_PENDING_GLOBAL
            || entries
                .pending
                .values()
                .filter(|pending| pending.session.owner == session.owner)
                .count()
                >= MAX_PENDING_OWNER
        {
            return Err(ApiError {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: "Too many pending Google consent attempts; wait and try again".into(),
            });
        }
        entries.pending.insert(
            hash(nonce.secret()),
            Pending {
                session,
                capability,
                verifier,
                expires: now + PENDING_AGE,
            },
        );
        Ok(url)
    }

    fn consume(&self, session: &Session, nonce: &str) -> Option<Pending> {
        if nonce.is_empty() || nonce.len() > 256 {
            return None;
        }
        let mut entries = self.entries();
        entries.prune(Instant::now());
        let key = hash(nonce);
        let pending = entries.pending.get(&key)?;
        if pending.session.owner != session.owner
            || !bool::from(pending.session.cookie_hash.ct_eq(&session.cookie_hash))
        {
            return None;
        }
        entries.pending.remove(&key)
    }

    async fn exchange(&self, pending: Pending, code: String) -> Result<(), ExchangeError> {
        if code.is_empty() || code.len() > 4096 || !code.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(ExchangeError);
        }
        let transport = LibraryExchange(self.exchange.clone());
        let response: BasicTokenResponse = self
            .client
            .exchange_code(AuthorizationCode::new(code))
            .set_pkce_verifier(pending.verifier)
            .request_async(&transport)
            .await
            .map_err(|_| ExchangeError)?;
        let permitted = response.scopes().is_some_and(|scopes| {
            scopes.len() == 1 && scopes[0].as_str() == pending.capability.scope()
        });
        let token = response.access_token();
        if !permitted
            || response.token_type() != &BasicTokenType::Bearer
            || !valid_online_token(token.secret())
        {
            return Err(ExchangeError);
        }
        let valid_for = response
            .expires_in()
            .filter(|ttl| !ttl.is_zero())
            .ok_or(ExchangeError)?
            .min(MAX_GRANT_AGE);
        let now = Instant::now();
        let id = Uuid::new_v4();
        let ExpiresAt { timestamp, epoch } = ExpiresAt::new(valid_for);
        if let GrantMode::Durable(slot) = &self.grant_mode {
            let store = slot.get().ok_or(ExchangeError)?;
            let metadata = GoogleGrantMetadata {
                id,
                scope: pending.capability.durable(),
                expires_epoch: epoch,
            };
            // Only the exact-scope online access token enters the dedicated store.
            // Nothing can inherit a refresh token or replace a previous connection.
            return if store
                .insert(pending.session.owner, &metadata, token.secret())
                .await
                .map_err(|_| ExchangeError)?
            {
                Ok(())
            } else {
                Err(ExchangeError)
            };
        }
        let mut entries = self.entries();
        entries.prune(now);
        if entries.grants.len() >= MAX_GRANTS_GLOBAL
            || entries
                .grants
                .values()
                .filter(|grant| grant.owner == pending.session.owner)
                .count()
                >= MAX_GRANTS_OWNER
        {
            return Err(ExchangeError);
        }

        // The response (including any unrequested refresh token) is dropped here.
        entries.grants.insert(
            id,
            Grant {
                metadata: ConnectionSummary {
                    id,
                    capability: pending.capability,
                    expires_at: timestamp,
                },
                owner: pending.session.owner,
                expires: now + valid_for,
                token: token.clone(),
            },
        );
        Ok(())
    }

    async fn list(&self, owner: Uuid) -> Result<Vec<ConnectionSummary>, ApiError> {
        if let GrantMode::Durable(slot) = &self.grant_mode {
            let store = slot.get().ok_or_else(durable_unavailable)?;
            return store
                .list(owner)
                .await
                .map_err(|_| durable_unavailable())?
                .into_iter()
                .filter(|entry| entry.expires_epoch > chrono::Utc::now().timestamp())
                .map(|entry| {
                    let expires_at = chrono::DateTime::from_timestamp(entry.expires_epoch, 0)
                        .ok_or_else(durable_unavailable)?;
                    Ok(ConnectionSummary {
                        id: entry.id,
                        capability: Capability::from_durable(entry.scope),
                        expires_at,
                    })
                })
                .collect();
        }
        let mut entries = self.entries();
        entries.prune(Instant::now());
        let mut results: Vec<_> = entries
            .grants
            .values()
            .filter(|grant| grant.owner == owner)
            .map(|grant| grant.metadata.clone())
            .collect();
        results.sort_by_key(|entry| (entry.expires_at, entry.id));
        Ok(results)
    }

    async fn drop_owned(&self, owner: Uuid, id: Uuid) -> Result<bool, ApiError> {
        if let GrantMode::Durable(slot) = &self.grant_mode {
            return slot
                .get()
                .ok_or_else(durable_unavailable)?
                .remove(owner, id)
                .await
                .map_err(|_| durable_unavailable());
        }
        let mut entries = self.entries();
        entries.prune(Instant::now());
        if entries
            .grants
            .get(&id)
            .is_some_and(|grant| grant.owner == owner)
        {
            return Ok(entries.grants.remove(&id).is_some());
        }
        Ok(false)
    }

    async fn bind_token(&self, owner: Uuid, id: Uuid, capability: Capability) -> Option<String> {
        if let GrantMode::Durable(slot) = &self.grant_mode {
            return slot
                .get()?
                .resolve(owner, id, capability.durable())
                .await
                .ok()
                .flatten();
        }
        let mut entries = self.entries();
        entries.prune(Instant::now());
        let grant = entries.grants.get(&id)?;
        // Don't inject a token that might expire while the run is starting.
        if grant.owner != owner
            || grant.metadata.capability != capability
            || grant.expires <= Instant::now() + Duration::from_secs(2)
        {
            return None;
        }
        Some(grant.token.secret().to_owned())
    }
}

/// A connection UUID is not a Vault key, and must not be persisted alongside a token.
pub(crate) fn validate_canvas_reference(data: &Value) -> Result<(), ApiError> {
    let kind = data["type"]
        .as_str()
        .or_else(|| data["nodeType"].as_str())
        .unwrap_or("");
    if Capability::for_node(kind).is_none() {
        return Ok(());
    }
    let config = &data["config"];
    let Some(connection) = config.get(CONNECTION_FIELD) else {
        return Ok(());
    };
    let Some(text) = connection.as_str() else {
        return Err(ApiError::bad_request("Google connection ID must be text"));
    };
    if text.is_empty() {
        return Ok(());
    }
    let id = Uuid::parse_str(text)
        .ok()
        .filter(|id| id.get_version() == Some(uuid::Version::Random));
    if id.is_none()
        || config
            .get("token")
            .is_some_and(|value| value.as_str() != Some(""))
    {
        return Err(ApiError::bad_request(
            "Use one valid Google connection ID or Vault token, not both",
        ));
    }
    Ok(())
}

pub(crate) fn canvas_has_reference(data: &Value) -> bool {
    let kind = data["type"]
        .as_str()
        .or_else(|| data["nodeType"].as_str())
        .unwrap_or("");
    Capability::for_node(kind).is_some()
        && data["config"]
            .get(CONNECTION_FIELD)
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
}

pub(crate) fn strip_empty_reference(kind: &str, config: &mut Value) {
    if Capability::for_node(kind).is_some()
        && config.get(CONNECTION_FIELD).and_then(Value::as_str) == Some("")
    {
        if let Some(config) = config.as_object_mut() {
            config.remove(CONNECTION_FIELD);
        }
    }
}

pub(crate) fn has_bound_reference(flow: &Flow) -> bool {
    flow.nodes.iter().any(|node| {
        Capability::for_node(&node.node_type.0).is_some()
            && node
                .config
                .get(CONNECTION_FIELD)
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
    })
}

/// The editable canvas and published deployment never contain resolved Google tokens.
/// This binding is called only on the temporary graph for an authenticated manual Start.
pub(crate) async fn bind_manual(
    flow: &mut Flow,
    owner: Uuid,
    google: Option<&GoogleConnect>,
) -> Result<(), ApiError> {
    if has_bound_reference(flow)
        && flow
            .nodes
            .iter()
            .any(|node| crate::routes::is_external_trigger(&node.node_type.0))
    {
        return Err(ApiError::bad_request(
            "Google Connect currently supports interactive manual Start only",
        ));
    }
    for node in &mut flow.nodes {
        let Some(capability) = Capability::for_node(&node.node_type.0) else {
            continue;
        };
        let Some(config) = node.config.as_object_mut() else {
            continue;
        };
        let connection = config.remove(CONNECTION_FIELD);
        let Some(reference) = connection
            .as_ref()
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let unavailable = || {
            ApiError::bad_request("Google connection unavailable, expired or scoped to a different connector; connect again")
        };
        let manager = google.ok_or_else(unavailable)?;
        let id = Uuid::parse_str(reference).map_err(|_| unavailable())?;
        let token = manager
            .bind_token(owner, id, capability)
            .await
            .ok_or_else(unavailable)?;
        config.insert("token".into(), Value::String(token));
    }
    Ok(())
}

pub(crate) fn protected_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/google-connect", get(list_connections))
        .route("/google-connect/start", post(begin))
        .route("/google-connect/{id}", axum::routing::delete(disconnect))
        .layer(middleware::from_fn(privacy))
}

// Attach this router outside the tracing layer: the callback query contains
// OAuth code/state. Operators must also suppress query logging for this path.
pub(crate) fn callback_routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(CALLBACK_PATH, get(callback))
        .layer(middleware::from_fn_with_state(state, auth::jwt_middleware))
        .layer(middleware::from_fn(privacy))
}

async fn privacy(request: Request, next: Next) -> Response {
    let mut reply = next.run(request).await;
    for (name, value) in [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ),
    ] {
        reply.headers_mut().insert(name, value);
    }
    reply
}

fn browser_session(claims: &Claims, headers: &HeaderMap) -> Result<Session, ApiError> {
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(ApiError::unauthorized(
            "Use the signed-in z8run browser session for Google Connect",
        ));
    }
    let cookie = auth::token_from_cookies(headers)
        .ok_or_else(|| ApiError::unauthorized("Sign in to z8run to connect Google"))?;
    Ok(Session {
        owner: claims.sub,
        cookie_hash: hash(&cookie),
    })
}

fn require_origin(connect: &GoogleConnect, headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        != Some(connect.origin.as_str())
    {
        return Err(ApiError::bad_request(
            "Google Connect requires the configured z8run browser origin",
        ));
    }
    Ok(())
}

fn enabled(state: &AppState) -> Result<&GoogleConnect, ApiError> {
    state
        .google_connect
        .as_deref()
        .filter(|connect| connect.grant_mode.ready())
        .ok_or(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "Google Connect is not enabled".into(),
        })
}

async fn list_connections(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<Value>, ApiError> {
    match &state.google_connect {
        Some(connect) if connect.grant_mode.ready() => Ok(Json(json!({
            "enabled":true, "storage":connect.grant_mode.name(), "connections":connect.list(claims.sub).await?,
        }))),
        _ => Ok(Json(json!({"enabled":false,"connections":[]}))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartConsent {
    capability: Capability,
}

async fn begin(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    headers: HeaderMap,
    Json(input): Json<StartConsent>,
) -> Result<Json<Value>, ApiError> {
    let connect = enabled(&state)?;
    require_origin(connect, &headers)?;
    let session = browser_session(&claims, &headers)?;
    let url = connect.start(session, input.capability)?;
    Ok(Json(json!({"authorization_url":url.as_str()})))
}

#[derive(Deserialize)]
struct Callback {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    headers: HeaderMap,
    query: Result<Query<Callback>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let connect = enabled(&state)?;
    let session = browser_session(&claims, &headers)?;
    let query = query
        .map_err(|_| ApiError::bad_request("Invalid Google callback"))?
        .0;
    let pending = query
        .state
        .as_deref()
        .and_then(|nonce| connect.consume(&session, nonce))
        .ok_or_else(|| {
            ApiError::bad_request(
                "Google consent expired or does not match this browser session; start again",
            )
        })?;
    let destination = match (query.code, query.error) {
        (_, Some(_)) => "/vault?google_connect=denied",
        (None, None) => "/vault?google_connect=failed",
        (Some(code), None) => {
            if connect.exchange(pending, code).await.is_ok() {
                "/vault?google_connect=connected"
            } else {
                "/vault?google_connect=failed"
            }
        }
    };
    Ok(Redirect::to(destination).into_response())
}

async fn disconnect(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let connect = enabled(&state)?;
    require_origin(connect, &headers)?;
    browser_session(&claims, &headers)?;
    if connect.drop_owned(claims.sub, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("Google connection not found"))
    }
}

#[cfg(test)]
mod tests;
