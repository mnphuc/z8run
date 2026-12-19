//! Review-only workflow drafts. Never resolve credentials, run nodes, call a
//! provider, persist canvas edits or publish a workflow from this endpoint.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;
use z8run_core::{
    flow::Flow,
    node::{Node, PortType},
    scheduler::ExecutionPlan,
};

use crate::{auth::Claims, error::ApiError, state::AppState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DraftRequest {
    base_updated_at: String,
    nodes: Vec<DraftNode>,
    edges: Vec<DraftEdge>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftNode {
    id: String,
    label: String,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Pass,
    Literal { value: Value },
    Extract { path: String },
}

#[derive(Deserialize)]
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
            Self::Pass => Ok(("function", "Code", json!({}))),
            Self::Literal { value } if safe_literal(value) && value.to_string().len() <= 4096 => {
                Ok(("function", "Code", json!({"outputValue":value})))
            }
            Self::Extract { path }
                if !path.is_empty() && path.len() <= 128 && path.split('.').all(small_id) =>
            {
                Ok(("json", "Braces", json!({"action":"extract","path":path})))
            }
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
