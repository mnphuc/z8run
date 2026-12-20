//! Retry only an explicitly captured, input-free, local manual graph.

use crate::{error::ApiError, routes, state::AppState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;
use z8run_core::{flow::Flow, node::Node};
use z8run_storage::retry_revision::{RetryRevision, MAX_GRAPH_BYTES};

const MAX_NODES: usize = 32;
const MAX_EDGES: usize = 64;
const FORMAT: u8 = 1;

#[derive(Deserialize, Serialize)]
struct Snapshot {
    format: u8,
    flow: Flow,
}

fn unsupported() -> ApiError {
    ApiError::bad_request(
        "Pinned retry only supports input-free local Function, JSON, Batch, Debug, and Delay nodes with safe static settings",
    )
}

fn scalar(value: &Value) -> bool {
    value.is_null() || value.is_boolean() || value.is_number()
}

fn path_segment(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn safe_config(node: &Node) -> bool {
    let Some(config) = node.config.as_object() else {
        return false;
    };
    match node.node_type.0.as_str() {
        "function" => {
            config.is_empty()
                || (config.len() == 1
                    && config.get("outputValue").is_some_and(|value| {
                        scalar(value)
                            || value
                                .as_array()
                                .is_some_and(|items| items.len() <= 128 && items.iter().all(scalar))
                    }))
        }
        "json" => config.iter().all(|(key, value)| match key.as_str() {
            "action" => matches!(value.as_str(), Some("parse" | "stringify" | "extract")),
            "path" => value
                .as_str()
                .is_some_and(|path| path.len() <= 128 && path.split('.').all(path_segment)),
            _ => false,
        }),
        "batch" => config.iter().all(|(key, value)| match key.as_str() {
            "size" => value.as_u64().is_some_and(|size| (1..=128).contains(&size)),
            "field" => value.as_str().is_some_and(|field| {
                field.len() <= 48 && (field.is_empty() || path_segment(field))
            }),
            _ => false,
        }),
        "debug" => config.is_empty(),
        "delay" => {
            config.is_empty()
                || (config.len() == 1
                    && config
                        .get("delayMs")
                        .and_then(Value::as_u64)
                        .is_some_and(|delay| delay <= 5_000))
        }
        _ => false,
    }
}

/// Deliberately discard visual metadata, free-text labels and global config.
/// The same projected graph is executed originally and on every pinned retry.
fn project(raw: Flow) -> Result<Flow, ApiError> {
    if raw.nodes.is_empty() || raw.nodes.len() > MAX_NODES || raw.edges.len() > MAX_EDGES {
        return Err(unsupported());
    }
    // One bounded Batch and no fan-in keep replay work bounded even when a
    // Function prepares a literal array. Repeated batching cannot multiply.
    if raw
        .nodes
        .iter()
        .filter(|node| node.node_type.0 == "batch")
        .count()
        > 1
    {
        return Err(unsupported());
    }
    let mut by_id = HashMap::new();
    for node in &raw.nodes {
        if !safe_config(node)
            || by_id.insert(node.id, node).is_some()
            || node.inputs.len() > 1
            || node.inputs.iter().any(|p| p.name != "input")
            || node.outputs.len() > 2
            || node
                .outputs
                .iter()
                .any(|p| !matches!(p.name.as_str(), "output" | "error"))
            || node
                .outputs
                .iter()
                .map(|p| &p.name)
                .collect::<HashSet<_>>()
                .len()
                != node.outputs.len()
        {
            return Err(unsupported());
        }
    }
    let mut targets = HashSet::new();
    for edge in &raw.edges {
        let Some(source) = by_id.get(&edge.from_node) else {
            return Err(unsupported());
        };
        let Some(target) = by_id.get(&edge.to_node) else {
            return Err(unsupported());
        };
        if !source
            .outputs
            .iter()
            .any(|port| port.name == edge.from_port)
            || !target.inputs.iter().any(|port| port.name == edge.to_port)
            || !targets.insert(edge.to_node)
        {
            return Err(unsupported());
        }
    }
    let mut flow = Flow::new("Pinned manual workflow");
    flow.id = raw.id;
    flow.created_at = raw.created_at;
    flow.updated_at = raw.updated_at;
    flow.nodes = raw.nodes;
    flow.edges = raw.edges;
    for node in &mut flow.nodes {
        node.name = node.node_type.0.clone();
        for port in node.inputs.iter_mut().chain(node.outputs.iter_mut()) {
            port.description.clear();
        }
    }
    flow.validate_acyclic().map_err(ApiError::from)?;
    Ok(flow)
}

pub(crate) async fn prepare(
    stored: &Flow,
    owner: Uuid,
) -> Result<(Flow, HashMap<String, Uuid>), ApiError> {
    // Never resolve Vault references, not even transiently on this path.
    let (raw, map) = routes::canvas_to_flow_with_vault(stored, owner, None).await?;
    if stored
        .metadata
        .positions
        .get("canvas_edges")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
        != raw.edges.len()
    {
        return Err(unsupported());
    }
    let mut graph = project(raw)?;
    graph.created_at = stored.created_at;
    graph.updated_at = stored.updated_at;
    Ok((graph, map))
}

pub(crate) async fn previous(
    state: &AppState,
    flow_id: Uuid,
    owner: Uuid,
    old_trace: Uuid,
) -> Result<(Flow, String), ApiError> {
    let pin = state
        .executions
        .load_retry_revision(flow_id, owner, old_trace)
        .await?
        .ok_or_else(|| ApiError::conflict("This execution has no retained retry revision"))?;
    if pin.graph.len() > MAX_GRAPH_BYTES {
        return Err(unsupported());
    }
    let snapshot: Snapshot = serde_json::from_str(&pin.graph).map_err(|_| unsupported())?;
    if snapshot.format != FORMAT
        || snapshot.flow.id != flow_id
        || snapshot.flow.updated_at.to_rfc3339() != pin.revision
    {
        return Err(unsupported());
    }
    Ok((project(snapshot.flow)?, pin.revision))
}

pub(crate) async fn start(
    state: &AppState,
    flow: Flow,
    owner: Uuid,
    revision: &str,
) -> Result<Uuid, ApiError> {
    let flow_id = flow.id;
    let trace = Uuid::now_v7();
    let graph = serde_json::to_string(&Snapshot {
        format: FORMAT,
        flow: flow.clone(),
    })
    .map_err(|_| ApiError::internal("Could not encode retry revision"))?;
    if graph.len() > MAX_GRAPH_BYTES {
        return Err(unsupported());
    }
    let snapshot = RetryRevision {
        revision: revision.to_string(),
        graph,
    };
    if !state
        .executions
        .remember_retry_revision(flow_id, owner, trace, &snapshot)
        .await?
    {
        return Err(ApiError::not_found("Flow not found"));
    }
    match state
        .engine
        .execute_manual_with_trace_if_idle(flow, trace)
        .await
    {
        Ok(trace) => Ok(trace),
        Err(error) => {
            if state
                .executions
                .forget_retry_revision(flow_id, owner, trace)
                .await
                .is_err()
            {
                tracing::warn!("Could not remove an unused retry revision");
            }
            if matches!(error, z8run_core::Z8Error::FlowNotRunnable { .. }) {
                return Err(ApiError::conflict("The flow already has an active run"));
            }
            Err(error.into())
        }
    }
}
