//! Bounded preview of purely local built-in transforms. A preview never
//! dispatches workflow events, stores a run, or resolves Vault references.

use crate::{auth::Claims, error::ApiError, state::AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Semaphore;
use uuid::Uuid;
use z8run_core::{
    engine::NodeExecutorFactory,
    message::FlowMessage,
    nodes::{
        json_transform::JsonTransformNodeFactory, limit::LimitNodeFactory,
        mapper::MapperNodeFactory, remove_duplicates::RemoveDuplicatesNodeFactory,
        split_out::SplitOutNodeFactory,
    },
};

static SLOTS: Semaphore = Semaphore::const_new(4);
const MAX_RESULTS: usize = 20;
const MAX_RESPONSE_BYTES: usize = 96 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Request {
    node_type: String,
    config: Value,
    input: Value,
}

#[derive(Serialize)]
pub(crate) struct PreviewItem {
    id: Uuid,
    port: String,
    value: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    results: Vec<PreviewItem>,
    total: usize,
    truncated: bool,
}

fn factory(kind: &str) -> Option<&'static dyn NodeExecutorFactory> {
    // Deliberately do not use the extensible runtime registry here. Even a
    // plugin that declares the same type cannot run in this endpoint.
    Some(match kind {
        "json" => &JsonTransformNodeFactory,
        "limit" => &LimitNodeFactory,
        "mapper" => &MapperNodeFactory,
        "remove-duplicates" => &RemoveDuplicatesNodeFactory,
        "split-out" => &SplitOutNodeFactory,
        _ => return None,
    })
}

pub(crate) async fn run(
    State(state): State<Arc<AppState>>,
    axum::Extension(claims): axum::Extension<Claims>,
    Path(flow_id): Path<Uuid>,
    Json(request): Json<Request>,
) -> Result<Json<Preview>, ApiError> {
    // Owner check, including for unsaved node settings within an existing draft.
    state.storage.get_flow_for_user(flow_id, claims.sub).await?;
    let _slot = SLOTS.try_acquire().map_err(|_| ApiError {
        status: StatusCode::TOO_MANY_REQUESTS,
        message: "Too many node previews; try again shortly".into(),
    })?;
    preview(request).await.map(Json)
}

async fn preview(request: Request) -> Result<Preview, ApiError> {
    let builder = factory(&request.node_type)
        .ok_or_else(|| ApiError::bad_request("This node does not support isolated preview"))?;
    if !request.config.is_object() {
        return Err(ApiError::bad_request("Node settings must be a JSON object"));
    }
    if request.node_type == "mapper" {
        let mappings = &request.config["mappings"];
        let count = mappings.as_array().map_or_else(
            || {
                mappings
                    .as_str()
                    .map_or(0, |value| value.split(',').count())
            },
            Vec::len,
        );
        if count > 32 {
            return Err(ApiError::bad_request(
                "Preview accepts at most 32 field mappings",
            ));
        }
        let path_ok = |s: &str| s.len() <= 256 && s.split('.').count() <= 16;
        if mappings.as_array().is_some_and(|entries| {
            entries.iter().any(|x| {
                ["from", "to"]
                    .iter()
                    .filter_map(|key| x[*key].as_str())
                    .any(|x| !path_ok(x))
            })
        }) || mappings.as_str().is_some_and(|entries| {
            entries
                .split(',')
                .any(|pair| pair.split(':').any(|path| !path_ok(path)))
        }) {
            return Err(ApiError::bad_request(
                "Preview accepts field paths of up to 16 levels",
            ));
        }
    }
    let executor = builder
        .create(request.config)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    executor
        .validate()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let input = FlowMessage::new(Uuid::nil(), "input", request.input, Uuid::now_v7());
    let outputs = executor
        .process(input)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let total = outputs.len();
    let mut used = 128;
    let mut results = Vec::new();
    for output in outputs.into_iter().take(MAX_RESULTS) {
        let value = if output.source_port == "error" {
            // Some nodes put the entire input in the error payload. Display
            // the actual error without returning that second copy of input.
            serde_json::json!({"error":output.payload["error"]})
        } else {
            output.payload
        };
        let item = PreviewItem {
            id: output.id,
            port: output.source_port,
            value,
        };
        let bytes = serde_json::to_vec(&item)
            .map_err(|_| ApiError::internal("Could not serialize node preview"))?
            .len();
        if used + bytes + 1 > MAX_RESPONSE_BYTES {
            break;
        }
        used += bytes + 1;
        results.push(item);
    }
    Ok(Preview {
        truncated: total != results.len(),
        results,
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn uses_real_rust_outputs_and_drops_echoed_error_input() {
        let result = preview(Request {
            node_type: "limit".into(),
            config: json!({"keep":"last","maxItems":2}),
            input: json!([1, 2, 3]),
        })
        .await
        .map_err(|e| e.message)
        .unwrap();
        assert_eq!(result.results[0].value, json!([2, 3]));
        let error = preview(Request {
            node_type: "json".into(),
            config: json!({"action":"parse"}),
            input: json!("not JSON"),
        })
        .await
        .map_err(|e| e.message)
        .unwrap();
        assert_eq!(error.results[0].port, "error");
        assert_eq!(error.results[0].value.as_object().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn caps_results_and_disallows_network_and_plugins() {
        let result = preview(Request {
            node_type: "split-out".into(),
            config: json!({}),
            input: json!({"items":vec![1;25]}),
        })
        .await
        .map_err(|e| e.message)
        .unwrap();
        assert_eq!(result.total, 25);
        assert_eq!(result.results.len(), 20);
        assert!(result.truncated);
        for kind in [
            "llm",
            "http-request",
            "database",
            "function",
            "merge-append",
            "plugin",
        ] {
            let result = preview(Request {
                node_type: kind.into(),
                config: json!({}),
                input: Value::Null,
            })
            .await;
            assert!(matches!(result, Err(e) if e.status == StatusCode::BAD_REQUEST));
        }
    }
}
