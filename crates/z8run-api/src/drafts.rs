//! Workflow draft preview, generation, and explicit apply. Only apply saves
//! the editable canvas; none of these endpoints execute or publish a flow.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use z8run_core::{
    flow::Flow,
    node::{Node, PortType},
    scheduler::ExecutionPlan,
};

use crate::{auth::Claims, error::ApiError, state::AppState};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftRequest {
    base_updated_at: String,
    nodes: Vec<DraftNode>,
    edges: Vec<DraftEdge>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DraftNode {
    id: String,
    label: String,
    operation: Operation,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Pass {},
    Keep {},
    Literal { value: Value },
    Extract { path: String },
    ParseJson {},
    StringifyJson {},
    FilterArrayEq { path: String, equals: String },
    MapFields { mappings: Vec<DraftMapping> },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DraftMapping {
    from: String,
    to: String,
}

fn safe_path(path: &str) -> bool {
    path.len() <= 128 && path.split('.').all(small_id)
}

fn safe_mappings(mappings: &[DraftMapping]) -> bool {
    let mut outputs = BTreeSet::new();
    let prefix = |a: &str, b: &str| b.strip_prefix(a).is_some_and(|rest| rest.starts_with('.'));
    (1..=8).contains(&mappings.len())
        && mappings.iter().enumerate().all(|(i, mapping)| {
            safe_path(&mapping.from)
                // Numeric array indexes must not have aliases such as 00 or 01.
                && !mapping.from.split('.').any(|part| {
                    part.len() > 1 && part.starts_with('0')
                        && part.bytes().all(|b| b.is_ascii_digit())
                })
                && small_id(&mapping.to)
                && !matches!(mapping.to.as_str(), "__proto__" | "prototype" | "constructor")
                && outputs.insert(mapping.to.as_str())
                // Do not duplicate a source subtree, even under different output names.
                && !mappings[..i].iter().any(|prior| {
                    prior.from == mapping.from
                        || prefix(&prior.from, &mapping.from)
                        || prefix(&mapping.from, &prior.from)
                })
        })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DraftEdge {
    source: String,
    target: String,
}

fn small_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn safe_literal(value: &Value) -> bool {
    let mut stack = vec![value];
    while let Some(item) = stack.pop() {
        match item {
            Value::String(s) if s.starts_with("vault:") => return false,
            Value::Array(items) => stack.extend(items),
            Value::Object(items) => stack.extend(items.values()),
            _ => {}
        }
    }
    true
}

impl Operation {
    fn canvas(&self) -> Result<(&'static str, &'static str, Value), ApiError> {
        match self {
            Self::Pass {} => Ok(("function", "Code", json!({}))),
            Self::Literal { value } if safe_literal(value) && value.to_string().len() <= 4096 => {
                Ok(("function", "Code", json!({"outputValue":value})))
            }
            Self::Extract { path } if safe_path(path) => {
                Ok(("json", "Braces", json!({"action":"extract","path":path})))
            }
            Self::ParseJson {} => Ok(("json", "Braces", json!({"action":"parse"}))),
            Self::StringifyJson {} => Ok(("json", "Braces", json!({"action":"stringify"}))),
            Self::FilterArrayEq { path, equals }
                if z8run_core::nodes::json_transform::valid_array_filter(path, equals) =>
            {
                Ok((
                    "json",
                    "Braces",
                    json!({"action":"filter_array_eq","path":path,"equals":equals}),
                ))
            }
            Self::MapFields { mappings } if safe_mappings(mappings) => Ok((
                "mapper",
                "ArrowRightLeft",
                json!({"mappings":mappings,"passThrough":false}),
            )),
            _ => Err(ApiError::bad_request("Unsupported draft configuration")),
        }
    }
}

fn node_signature(node: &Value) -> (&Value, &Value, &Value) {
    let data = &node["data"];
    (&data["type"], &data["label"], &data["config"])
}

type EdgeKey = (String, String, String, String);

fn edges(nodes: Option<&Vec<Value>>) -> BTreeSet<EdgeKey> {
    nodes
        .into_iter()
        .flatten()
        .filter_map(|edge| {
            Some((
                edge["source"].as_str()?.to_string(),
                edge["sourceHandle"]
                    .as_str()
                    .unwrap_or("output")
                    .to_string(),
                edge["target"].as_str()?.to_string(),
                edge["targetHandle"].as_str().unwrap_or("input").to_string(),
            ))
        })
        .collect()
}

fn preview(stored: &Flow, body: DraftRequest) -> Result<Value, ApiError> {
    let revision = stored.updated_at.to_rfc3339();
    if body.base_updated_at != revision {
        return Err(ApiError::conflict(
            "Saved workflow changed; refresh the draft",
        ));
    }
    if body.nodes.is_empty() || body.nodes.len() > 32 || body.edges.len() > 64 {
        return Err(ApiError::bad_request(
            "A draft must contain 1–32 nodes and at most 64 connections",
        ));
    }

    let mut graph = Flow::new("Draft validation");
    let mut known = BTreeMap::new();
    let mut canvas_nodes = Vec::new();
    let port = |id: &str| json!({"id":id,"name":id,"type":"any"});
    for (i, node) in body.nodes.iter().enumerate() {
        if !small_id(&node.id)
            || node.label.trim().is_empty()
            || node.label.chars().count() > 80
            || node.label.chars().any(char::is_control)
        {
            return Err(ApiError::bad_request(
                "Draft node IDs and labels must be short and nonempty",
            ));
        }
        let (kind, icon, config) = node.operation.canvas()?;
        let core = Node::new(&node.label, kind)
            .with_input("input", PortType::Any)
            .with_output("output", PortType::Any);
        if known.insert(node.id.as_str(), core.id).is_some() {
            return Err(ApiError::bad_request("Duplicate draft node ID"));
        }
        graph.add_node(core);
        canvas_nodes.push(json!({
            "id":node.id, "type":"z8node", "position":{"x":(i%4)*250,"y":(i/4)*140},
            "data":{"type":kind, "label":node.label, "category":"process", "icon":icon,
                "config":config, "inputs":[port("input")],"outputs":[port("output")],"status":"idle"}
        }));
    }

    let mut seen = BTreeSet::new();
    let mut canvas_edges = Vec::new();
    for (i, edge) in body.edges.iter().enumerate() {
        let endpoints = (
            known.get(edge.source.as_str()),
            known.get(edge.target.as_str()),
        );
        let (Some(from), Some(to)) = endpoints else {
            return Err(ApiError::bad_request(
                "Draft connection refers to an unknown node",
            ));
        };
        if !seen.insert((from, to)) {
            return Err(ApiError::bad_request("Duplicate draft connection"));
        }
        graph
            .connect(*from, "output", *to, "input")
            .map_err(|_| ApiError::bad_request("Invalid draft connection"))?;
        canvas_edges.push(json!({
            "id":format!("draft-edge-{}", i+1), "source":edge.source, "target":edge.target,
            "sourceHandle":"output", "targetHandle":"input",
        }));
    }
    ExecutionPlan::compile(&graph)
        .map_err(|_| ApiError::bad_request("Draft must be an acyclic graph"))?;

    let original: BTreeMap<&str, &Value> = stored
        .metadata
        .positions
        .get("canvas_nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|node| Some((node["id"].as_str()?, node)))
        .collect();
    let mut added_nodes = Vec::new();
    let mut updated_nodes = Vec::new();
    for node in &canvas_nodes {
        let id = node["id"].as_str().unwrap();
        match original.get(id) {
            None => added_nodes.push(id),
            Some(previous) if node_signature(previous) != node_signature(node) => {
                updated_nodes.push(id)
            }
            Some(_) => {}
        }
    }
    let removed_nodes: Vec<_> = original
        .keys()
        .copied()
        .filter(|id| !known.contains_key(id))
        .collect();
    let old_edges = edges(
        stored
            .metadata
            .positions
            .get("canvas_edges")
            .and_then(Value::as_array),
    );
    let new_edges = edges(Some(&canvas_edges));

    Ok(json!({
        "mode":"preview", "base_updated_at":revision, "requires_review":true,
        "proposal": &body,
        "review_id": review_id(stored.id, &body),
        "canvas_nodes":canvas_nodes,"canvas_edges":canvas_edges,
        "changes":{
            "added_nodes":added_nodes,"updated_nodes":updated_nodes,"removed_nodes":removed_nodes,
            "added_edges":new_edges.difference(&old_edges).count(),
            "removed_edges":old_edges.difference(&new_edges).count()
        }
    }))
}

pub(crate) async fn preview_draft(
    State(state): State<Arc<AppState>>,
    axum::Extension(claims): axum::Extension<Claims>,
    Path(id): Path<Uuid>,
    Json(body): Json<DraftRequest>,
) -> Result<Json<Value>, ApiError> {
    let stored = state.storage.get_flow_for_user(id, claims.sub).await?;
    preview(&stored, body).map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Intent {
    Create,
    Repair,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerateRequest {
    base_updated_at: String,
    instruction: String,
    intent: Intent,
    allow_model_request: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelDraft {
    nodes: Vec<DraftNode>,
    edges: Vec<DraftEdge>,
}

struct PriorNode {
    id: String,
    label: String,
    operation: Operation,
}

fn prior_node(node: &Value) -> Option<(&'static str, PriorNode)> {
    let id = node["id"].as_str().filter(|id| small_id(id))?;
    let data = &node["data"];
    let cfg = data["config"].as_object()?;
    let (kind, operation) = match data["type"].as_str()? {
        "function" if cfg.is_empty() => ("pass", Operation::Pass {}),
        "function" if cfg.len() == 1 => (
            "literal",
            Operation::Literal {
                value: cfg.get("outputValue")?.clone(),
            },
        ),
        "json" if cfg.len() == 1 && cfg.get("action")?.as_str()? == "parse" => {
            ("parse_json", Operation::ParseJson {})
        }
        "json" if cfg.len() == 1 && cfg.get("action")?.as_str()? == "stringify" => {
            ("stringify_json", Operation::StringifyJson {})
        }
        "json" if cfg.len() == 2 && cfg.get("action")?.as_str()? == "extract" => (
            "extract",
            Operation::Extract {
                path: cfg.get("path")?.as_str()?.to_string(),
            },
        ),
        "json" if cfg.len() == 3 && cfg.get("action")?.as_str()? == "filter_array_eq" => (
            "filter_array_eq",
            Operation::FilterArrayEq {
                path: cfg.get("path")?.as_str()?.to_string(),
                equals: cfg.get("equals")?.as_str()?.to_string(),
            },
        ),
        "mapper" if cfg.len() == 2 && cfg.get("passThrough")?.as_bool() == Some(false) => (
            "map_fields",
            Operation::MapFields {
                mappings: serde_json::from_value(cfg.get("mappings")?.clone()).ok()?,
            },
        ),
        _ => return None,
    };
    operation.canvas().ok()?;
    Some((
        kind,
        PriorNode {
            id: id.to_string(),
            label: data["label"].as_str()?.to_string(),
            operation,
        },
    ))
}

/// No original labels, IDs, configuration, URLs or payloads go to the model.
fn repair_shape(stored: &Flow) -> Result<(Value, BTreeMap<String, PriorNode>), ApiError> {
    let items = stored
        .metadata
        .positions
        .get("canvas_nodes")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= 32)
        .ok_or_else(|| {
            ApiError::bad_request("Repair needs an existing draft-compatible workflow")
        })?;
    let mut nodes = Vec::new();
    let mut aliases = BTreeMap::new();
    let mut originals = BTreeMap::new();
    for (idx, old) in items.iter().enumerate() {
        let alias = format!("n{}", idx + 1);
        let (kind, node) = prior_node(old).ok_or_else(|| {
            ApiError::bad_request("This workflow has operations outside the draft repair scope")
        })?;
        if aliases.insert(node.id.clone(), alias.clone()).is_some() {
            return Err(ApiError::bad_request(
                "Cannot repair a workflow with duplicate node IDs",
            ));
        }
        nodes.push(json!({"id":alias,"kind":kind}));
        originals.insert(alias, node);
    }
    let raw_edges = stored
        .metadata
        .positions
        .get("canvas_edges")
        .and_then(Value::as_array);
    let old_edges = edges(raw_edges);
    if old_edges.len() > 64 || old_edges.len() != raw_edges.map_or(0, Vec::len) {
        return Err(ApiError::bad_request(
            "Existing workflow has unsupported connection metadata",
        ));
    }
    let mut shape_edges = Vec::new();
    for (from, source_handle, to, target_handle) in old_edges {
        let (source, target) = match (aliases.get(&from), aliases.get(&to)) {
            (Some(source), Some(target))
                if source_handle == "output" && target_handle == "input" =>
            {
                (source, target)
            }
            _ => {
                return Err(ApiError::bad_request(
                    "Existing workflow uses unsupported connections",
                ))
            }
        };
        shape_edges.push(json!({"source":source,"target":target}));
    }
    Ok((json!({"nodes":nodes,"edges":shape_edges}), originals))
}

fn restore_aliases(
    draft: &mut ModelDraft,
    originals: &BTreeMap<String, PriorNode>,
) -> Result<(), ApiError> {
    fn restore(id: &mut String, originals: &BTreeMap<String, PriorNode>) -> Result<(), ApiError> {
        if let Some(prior) = originals.get(id.as_str()) {
            *id = prior.id.clone();
        } else if !id.starts_with("new-") || originals.values().any(|prior| prior.id == *id) {
            return Err(ApiError::bad_request(
                "Repair must refer to existing aliases or unused new- IDs",
            ));
        }
        Ok(())
    }
    for node in &mut draft.nodes {
        if matches!(node.operation, Operation::Keep {}) {
            let prior = originals
                .get(node.id.as_str())
                .ok_or_else(|| ApiError::bad_request("Only an existing alias can use keep"))?;
            node.operation = prior.operation.clone();
            node.label = prior.label.clone();
        }
        restore(&mut node.id, originals)?;
    }
    for edge in &mut draft.edges {
        restore(&mut edge.source, originals)?;
        restore(&mut edge.target, originals)?;
    }
    Ok(())
}

pub(crate) async fn generate_draft(
    State(state): State<Arc<AppState>>,
    axum::Extension(claims): axum::Extension<Claims>,
    Path(id): Path<Uuid>,
    Json(body): Json<GenerateRequest>,
) -> Result<Json<Value>, ApiError> {
    let model = state.draft_model.as_ref().ok_or(ApiError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: "Draft model is not enabled".into(),
    })?;
    if !body.allow_model_request
        || body.instruction.trim().is_empty()
        || body.instruction.len() > 2_000
    {
        return Err(ApiError::bad_request(
            "Model work requires explicit consent and a prompt of at most 2000 bytes",
        ));
    }
    let stored = state.storage.get_flow_for_user(id, claims.sub).await?;
    if body.base_updated_at != stored.updated_at.to_rfc3339() {
        return Err(ApiError::conflict(
            "Saved workflow changed; refresh the draft",
        ));
    }
    let (shape, originals) = match body.intent {
        Intent::Create => (None, None),
        Intent::Repair => {
            let (shape, originals) = repair_shape(&stored)?;
            (Some(shape), Some(originals))
        }
    };
    let _slot = state.draft_slots.try_acquire().map_err(|_| ApiError {
        status: StatusCode::TOO_MANY_REQUESTS,
        message: "This server is busy generating AI drafts. Try again when a preview finishes."
            .into(),
    })?;
    let response = model
        .propose(&body.instruction, shape)
        .await
        .map_err(|_| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: "Draft model returned no usable proposal".into(),
        })?;
    if response.len() > 64 * 1024 {
        return Err(ApiError::bad_request("Generated proposal is too large"));
    }
    let mut candidate: ModelDraft = serde_json::from_str(&response)
        .map_err(|_| ApiError::bad_request("Generated proposal does not match the draft schema"))?;
    if let Some(originals) = originals.as_ref() {
        restore_aliases(&mut candidate, originals)?;
    }
    // Recheck ownership and the saved revision after waiting on a model.
    let current = state.storage.get_flow_for_user(id, claims.sub).await?;
    preview(
        &current,
        DraftRequest {
            base_updated_at: body.base_updated_at,
            nodes: candidate.nodes,
            edges: candidate.edges,
        },
    )
    .map(Json)
}

/// A content identifier, not an authorization token. Authorization is the
/// owner's session, explicit confirmation, validation, and the atomic revision check.
fn review_id(id: Uuid, proposal: &DraftRequest) -> String {
    let text = serde_json::to_vec(&(id, proposal)).expect("serializable draft");
    hex::encode(Sha256::digest(text))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyRequest {
    confirmed: bool,
    review_id: String,
    proposal: DraftRequest,
}

pub(crate) async fn apply_draft(
    State(state): State<Arc<AppState>>,
    axum::Extension(claims): axum::Extension<Claims>,
    Path(id): Path<Uuid>,
    Json(body): Json<ApplyRequest>,
) -> Result<Json<Value>, ApiError> {
    let mut saved = state.storage.get_flow_for_user(id, claims.sub).await?;
    if !body.confirmed || body.review_id != review_id(id, &body.proposal) {
        return Err(ApiError::bad_request(
            "Explicit confirmation and the matching reviewed proposal are required",
        ));
    }
    let candidate = preview(&saved, body.proposal)?;
    let expected = saved.updated_at;
    for key in ["canvas_nodes", "canvas_edges"] {
        saved
            .metadata
            .positions
            .insert(key.to_string(), candidate[key].clone());
    }
    if crate::error_workflow::opted_in(&saved) && !crate::error_workflow::eligible(&saved) {
        return Err(ApiError::bad_request(
            "The reviewed canvas does not meet the error workflow requirements",
        ));
    }
    saved.updated_at = chrono::Utc::now().max(expected + chrono::Duration::microseconds(1));
    if !state
        .storage
        .save_reviewed_canvas(&saved, claims.sub, expected)
        .await?
    {
        return Err(ApiError::conflict(
            "Saved workflow changed; review a new draft",
        ));
    }
    Ok(Json(
        json!({"id":id,"updated_at":saved.updated_at.to_rfc3339(),"status":"saved","published":false}),
    ))
}

#[cfg(test)]
mod strict_operation_tests {
    use super::*;

    #[test]
    fn parameterless_operations_keep_the_same_wire_shape_and_refuse_extras() {
        for kind in ["pass", "keep", "parse_json", "stringify_json"] {
            let expected = json!({"kind":kind});
            let parsed: Operation = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(serde_json::to_value(parsed).unwrap(), expected);
            assert!(
                serde_json::from_value::<Operation>(json!({"kind":kind,"code":"fixture"})).is_err(),
                "an extra field must be rejected for {kind}",
            );
        }
    }
}
