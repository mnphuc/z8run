//! Each authenticated account selects its own model and supplies its own key.
use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, State},
    http::{header, HeaderValue, StatusCode},
    middleware,
    response::Response,
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    auth::Claims,
    draft_model::{DraftModel, Provider},
    error::ApiError,
    state::AppState,
};
use z8run_storage::credential_vault::DraftProfile;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/settings/ai", get(settings).put(save).delete(remove))
        .route("/settings/ai/test", post(test_connection))
        .layer(DefaultBodyLimit::max(8 * 1024))
        .layer(middleware::map_response(|mut response: Response| async {
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }))
}

#[derive(Serialize)]
struct Status {
    configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<Provider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsInput {
    provider: Provider,
    model: String,
    api_key: Option<String>,
}

async fn profile(state: &AppState, owner: Uuid) -> Result<Option<DraftProfile>, ApiError> {
    state
        .vault
        .draft_profile(owner)
        .await
        .map_err(|_| ApiError::internal("Could not load AI settings"))
}

fn provider_from_profile(profile: &DraftProfile) -> Result<Provider, ApiError> {
    Provider::parse(&profile.provider)
        .ok_or_else(|| ApiError::internal("Invalid saved AI provider"))
}

async fn settings(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<Status>, ApiError> {
    let status = match profile(&state, claims.sub).await? {
        Some(saved) => Status {
            configured: true,
            provider: Some(provider_from_profile(&saved)?),
            model: Some(saved.model),
        },
        None => Status {
            configured: false,
            provider: None,
            model: None,
        },
    };
    Ok(Json(status))
}

async fn save(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    input: Result<Json<SettingsInput>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    let Json(input) = input.map_err(|error| ApiError {
        status: error.status(),
        message: "Invalid AI settings request".into(),
    })?;
    let model = input.model.trim();
    if model.is_empty()
        || model.len() > 128
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_/.:".contains(&b))
    {
        return Err(ApiError::bad_request("Enter a valid model ID"));
    }
    let key = input
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if key.is_some_and(|key| key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic())) {
        return Err(ApiError::bad_request("Enter a valid API key"));
    }
    if !state
        .vault
        .save_draft_profile(claims.sub, input.provider.id(), model, key)
        .await
        .map_err(|_| ApiError::internal("Could not save AI settings"))?
    {
        return Err(ApiError::bad_request(
            "An API key is required for the selected provider",
        ));
    }
    Ok(Json(Status {
        configured: true,
        provider: Some(input.provider),
        model: Some(model.to_owned()),
    }))
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
) -> Result<StatusCode, ApiError> {
    state
        .vault
        .delete_draft_profile(claims.sub)
        .await
        .map_err(|_| ApiError::internal("Could not remove AI settings"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn propose_for_account(
    state: &AppState,
    owner: Uuid,
    instruction: &str,
    shape: Option<Value>,
) -> Result<String, ApiError> {
    let saved = profile(state, owner).await?.ok_or_else(|| {
        ApiError::conflict("Set up AI for your account before creating an AI draft")
    })?;
    let _slot = state.draft_slots.try_acquire().map_err(|_| ApiError {
        status: StatusCode::TOO_MANY_REQUESTS,
        message: "This server is busy generating AI drafts. Try again when a preview finishes."
            .into(),
    })?;
    let result = match state.draft_model.as_ref() {
        Some(test_model) => test_model.propose(instruction, shape).await,
        None => {
            provider_from_profile(&saved)?
                .model(saved.model, saved.api_key, state.draft_timeout)
                .propose(instruction, shape)
                .await
        }
    };
    result.map_err(|_| ApiError {
        status: StatusCode::BAD_GATEWAY,
        message: "Draft model returned no usable response. Check your model and API key.".into(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestInput {}

async fn test_connection(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    Json(_): Json<TestInput>,
) -> Result<Json<Value>, ApiError> {
    // Only a synthetic prompt is sent, with no stored workflow data.
    let result = propose_for_account(
        &state,
        claims.sub,
        r#"This is a connection test. Return JSON with exactly one pass node and no edges, e.g. {"nodes":[{"id":"probe","label":"Probe","operation":{"kind":"pass"}}],"edges":[]}."#,
        None,
    )
    .await?;
    let value: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
    let valid = value["nodes"]
        .as_array()
        .is_some_and(|nodes| nodes.len() == 1 && nodes[0]["operation"]["kind"] == "pass")
        && value["edges"].as_array().is_some_and(Vec::is_empty);
    if !valid {
        return Err(ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: "The model did not return the expected JSON response".into(),
        });
    }
    Ok(Json(json!({"ok": true})))
}
