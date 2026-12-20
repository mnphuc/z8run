//! Best-effort, in-process failure dispatch for recorded webhook executions.

use std::sync::{Arc, Weak};

use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tracing::warn;
use uuid::Uuid;
use z8run_core::{
    engine::{FailureHandlerRef, FlowEngine},
    flow::Flow,
    message::FlowMessage,
};
use z8run_storage::{credential_vault::CredentialVault, repository::FlowRepository};

pub(crate) const TARGET_KEY: &str = "error_handler_id";
pub(crate) const ENABLED_KEY: &str = "accepts_flow_errors";

pub(crate) fn target(flow: &Flow) -> Option<Uuid> {
    flow.metadata
        .positions
        .get(TARGET_KEY)?
        .as_str()?
        .parse()
        .ok()
}

pub(crate) fn opted_in(flow: &Flow) -> bool {
    flow.metadata
        .positions
        .get(ENABLED_KEY)
        .and_then(Value::as_bool)
        == Some(true)
}

/// A handler must have an unambiguous entry point and cannot contain a
/// public or scheduled trigger.
pub(crate) fn eligible(flow: &Flow) -> bool {
    let Some(nodes) = flow
        .metadata
        .positions
        .get("canvas_nodes")
        .and_then(Value::as_array)
    else {
        return false;
    };
    let edges = flow
        .metadata
        .positions
        .get("canvas_edges")
        .and_then(Value::as_array);
    let mut roots = 0;
    for node in nodes {
        let Some(id) = node["id"].as_str() else {
            return false;
        };
        let kind = node["data"]["type"]
            .as_str()
            .or_else(|| node["data"]["nodeType"].as_str())
            .unwrap_or("");
        if crate::routes::is_external_trigger(kind)
            || kind == crate::subflows::CALL
            || crate::google_connect::canvas_has_reference(&node["data"])
        {
            return false;
        }
        if !edges.is_some_and(|edges| edges.iter().any(|edge| edge["target"].as_str() == Some(id)))
        {
            roots += 1;
        }
    }
    roots == 1
}

pub(crate) struct Dispatcher {
    engine: Weak<FlowEngine>,
    storage: Arc<dyn FlowRepository>,
    vault: Arc<dyn CredentialVault>,
    slots: Arc<Semaphore>,
}

impl Dispatcher {
    pub(crate) fn new(
        engine: Weak<FlowEngine>,
        storage: Arc<dyn FlowRepository>,
        vault: Arc<dyn CredentialVault>,
    ) -> Self {
        Self {
            engine,
            storage,
            vault,
            slots: Arc::new(Semaphore::new(32)),
        }
    }

    pub(crate) fn dispatch(
        &self,
        link: FailureHandlerRef,
        source: Uuid,
        trace: Uuid,
        execution_id: Uuid,
    ) {
        if link.target_id == source {
            return;
        }
        let Some(engine) = self.engine.upgrade() else {
            return;
        };
        let Ok(permit) = Arc::clone(&self.slots).try_acquire_owned() else {
            warn!(%source, %trace, "Failure handler dispatch limit reached");
            return;
        };
        let storage = Arc::clone(&self.storage);
        let vault = Arc::clone(&self.vault);
        tokio::spawn(async move {
            let _permit = permit;
            let stored = match storage
                .get_flow_for_user(link.target_id, link.owner_id)
                .await
            {
                Ok(stored) if opted_in(&stored) && eligible(&stored) => stored,
                _ => {
                    warn!(%source, %trace, "Configured failure handler unavailable");
                    return;
                }
            };
            let Ok((flow, _)) =
                crate::routes::canvas_to_flow(&stored, link.owner_id, vault.as_ref()).await
            else {
                warn!(%source, %trace, "Configured failure handler could not be built");
                return;
            };
            let trigger = FlowMessage::new(
                Uuid::nil(),
                "workflow_error",
                json!({
                    "event": "workflow_failed",
                    "code": "execution_failed",
                    "flow_id": source,
                    "trace_id": trace,
                    "execution_id": execution_id,
                }),
                Uuid::now_v7(),
            );
            if engine.execute_handler_if_idle(flow, trigger).await.is_err() {
                warn!(%source, %trace, "Configured failure handler was busy or could not start");
            }
        });
    }
}
