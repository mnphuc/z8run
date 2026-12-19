//! Compile explicit same-owner subflow calls for manually started workflows.
//! Calls are inlined into one DAG; there is no second independent execution.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;
use z8run_core::flow::Flow;
use z8run_storage::{credential_vault::CredentialVault, repository::FlowRepository};

use crate::{error::ApiError, routes};

pub(crate) const CALL: &str = "subflow";
pub(crate) const OPT_IN: &str = "accepts_subflow_calls";
const MAX_DEPTH: usize = 4;
const MAX_NODES: usize = 256;
const MAX_EDGES: usize = 1024;

pub(crate) fn opted_in(flow: &Flow) -> bool {
    flow.metadata.positions.get(OPT_IN).and_then(Value::as_bool) == Some(true)
}

pub(crate) fn contains_call(flow: &Flow) -> bool {
    flow.nodes.iter().any(|node| node.node_type.0 == CALL)
}

pub(crate) async fn compile_manual(
    stored: &Flow,
    owner: Uuid,
    storage: &dyn FlowRepository,
    vault: &dyn CredentialVault,
) -> Result<(Flow, HashMap<String, Uuid>), ApiError> {
    let (mut flow, mut map) = routes::canvas_to_flow(stored, owner, vault).await?;
    if !contains_call(&flow) {
        return Ok((flow, map));
    }

    let mut context = Expansion {
        chain: vec![stored.id],
        remaining_nodes: MAX_NODES,
        remaining_edges: MAX_EDGES,
        snapshots: HashMap::new(),
    };
    let calls = inline(stored, &mut flow, owner, storage, vault, &mut context).await?;
    for id in map.values_mut() {
        if let Some((entry, _)) = calls.get(id) {
            *id = *entry;
        }
    }
    Ok((flow, map))
}

type Ends = HashMap<Uuid, (Uuid, Uuid)>;

struct Expansion {
    chain: Vec<Uuid>,
    remaining_nodes: usize,
    remaining_edges: usize,
    // Within one parent execution, calls to the same workflow always use the
    // same saved graph even if somebody edits it during compilation.
    snapshots: HashMap<Uuid, Arc<(Flow, Flow)>>,
}

async fn inline(
    stored: &Flow,
    graph: &mut Flow,
    owner: Uuid,
    storage: &dyn FlowRepository,
    vault: &dyn CredentialVault,
    context: &mut Expansion,
) -> Result<Ends, ApiError> {
    if graph.nodes.len() > context.remaining_nodes || graph.edges.len() > context.remaining_edges {
        return Err(ApiError::bad_request("Subflow expansion is too large"));
    }
    context.remaining_nodes -= graph.nodes.len();
    context.remaining_edges -= graph.edges.len();
    if stored
        .metadata
        .positions
        .get("canvas_edges")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
        != graph.edges.len()
        || graph
            .nodes
            .iter()
            .map(|node| node.id)
            .collect::<HashSet<_>>()
            .len()
            != graph.nodes.len()
    {
        return Err(ApiError::bad_request(
            "Subflow graph has invalid node IDs or connections",
        ));
    }
    if graph
        .nodes
        .iter()
        .any(|node| routes::is_external_trigger(&node.node_type.0))
    {
        return Err(ApiError::bad_request(
            "Subflow calls and targets cannot have external triggers",
        ));
    }

    let mut ends = HashMap::new();
    let mut added_nodes = Vec::new();
    let mut added_edges = Vec::new();
    for node in graph.nodes.iter().filter(|node| node.node_type.0 == CALL) {
        let target: Uuid = node.config["workflow_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .ok_or_else(|| ApiError::bad_request("A Subflow node needs a workflow_id UUID"))?;
        if context.chain.contains(&target) {
            return Err(ApiError::bad_request(
                "Recursive subflow calls are not supported",
            ));
        }
        if context.chain.len() > MAX_DEPTH {
            return Err(ApiError::bad_request(
                "Maximum subflow nesting depth exceeded",
            ));
        }
        let snapshot = if let Some(snapshot) = context.snapshots.get(&target) {
            Arc::clone(snapshot)
        } else {
            let child = storage.get_flow_for_user(target, owner).await?;
            if !opted_in(&child) {
                return Err(ApiError::bad_request(
                    "Target workflow has not enabled subflow calls",
                ));
            }
            let (graph, _) = routes::canvas_to_flow(&child, owner, vault).await?;
            let snapshot = Arc::new((child, graph));
            context.snapshots.insert(target, Arc::clone(&snapshot));
            snapshot
        };
        let (child, unexpanded) = snapshot.as_ref();
        let mut child_graph = unexpanded.clone();
        context.chain.push(target);
        let expansion = Box::pin(inline(
            child,
            &mut child_graph,
            owner,
            storage,
            vault,
            context,
        ))
        .await;
        context.chain.pop();
        expansion?;
        let (entry, exit) = endpoints(&child_graph)?;
        let scoped = |id: Uuid| Uuid::new_v5(&node.id, id.as_bytes());
        for mut member in child_graph.nodes {
            member.id = scoped(member.id);
            added_nodes.push(member);
        }
        for mut edge in child_graph.edges {
            edge.id = scoped(edge.id);
            edge.from_node = scoped(edge.from_node);
            edge.to_node = scoped(edge.to_node);
            added_edges.push(edge);
        }
        ends.insert(node.id, (scoped(entry), scoped(exit)));
    }
    for edge in &mut graph.edges {
        if let Some((_, exit)) = ends.get(&edge.from_node) {
            if edge.from_port != "output" {
                return Err(ApiError::bad_request(
                    "Subflow has only an output port named output",
                ));
            }
            edge.from_node = *exit;
        }
        if let Some((entry, _)) = ends.get(&edge.to_node) {
            if edge.to_port != "input" {
                return Err(ApiError::bad_request(
                    "Subflow has only an input port named input",
                ));
            }
            edge.to_node = *entry;
        }
    }
    graph.nodes.retain(|node| !ends.contains_key(&node.id));
    graph.nodes.extend(added_nodes);
    graph.edges.extend(added_edges);
    graph
        .validate_acyclic()
        .map_err(|_| ApiError::bad_request("Subflow graph must be acyclic"))?;
    Ok(ends)
}

fn endpoints(graph: &Flow) -> Result<(Uuid, Uuid), ApiError> {
    let mut roots = graph
        .nodes
        .iter()
        .filter(|node| !graph.edges.iter().any(|edge| edge.to_node == node.id));
    let mut leaves = graph
        .nodes
        .iter()
        .filter(|node| !graph.edges.iter().any(|edge| edge.from_node == node.id));
    match (roots.next(), roots.next(), leaves.next(), leaves.next()) {
        (Some(entry), None, Some(exit), None)
            if entry.inputs.iter().any(|port| port.name == "input")
                && exit.outputs.iter().any(|port| port.name == "output") =>
        {
            Ok((entry.id, exit.id))
        }
        _ => Err(ApiError::bad_request(
            "Target workflow needs one entry with an input port and one exit with an output port",
        )),
    }
}
