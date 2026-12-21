//! Flow execution engine.
//!
//! Receives a flow, compiles it into an execution plan,
//! and orchestrates concurrent node execution using Tokio.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, Notify, RwLock};
use tracing::{debug, error, info, instrument, warn};
use uuid::Uuid;

use crate::error::{Z8Error, Z8Result};
use crate::flow::{Flow, FlowStatus};
use crate::message::FlowMessage;
use crate::nodes::merge_append;
use crate::scheduler::ExecutionPlan;

/// Pre-authorized handler selected by the caller for this one execution.
#[derive(Debug, Clone, Copy)]
pub struct FailureHandlerRef {
    pub owner_id: Uuid,
    pub target_id: Uuid,
}

/// Event emitted by the engine during execution.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// A flow started executing.
    FlowStarted {
        flow_id: Uuid,
        trace_id: Uuid,
        has_trigger_payload: bool,
        failure_handler: Option<FailureHandlerRef>,
    },
    /// A node started processing.
    NodeStarted { flow_id: Uuid, node_id: Uuid },
    /// A node finished processing.
    NodeCompleted {
        flow_id: Uuid,
        node_id: Uuid,
        duration_us: u64,
        /// Truncated output payload for UI display (first output message).
        output_preview: Option<serde_json::Value>,
    },
    /// A node was skipped (received no message in a conditional branch).
    NodeSkipped { flow_id: Uuid, node_id: Uuid },
    /// A node failed.
    NodeError {
        flow_id: Uuid,
        node_id: Uuid,
        error: String,
    },
    /// A message was sent between nodes.
    MessageSent {
        flow_id: Uuid,
        from_node: Uuid,
        to_node: Uuid,
        message_id: Uuid,
        /// Truncated payload for UI display.
        payload_preview: Option<serde_json::Value>,
    },
    /// A streaming chunk from a node (e.g., LLM token).
    StreamChunk {
        flow_id: Uuid,
        node_id: Uuid,
        chunk: String,
        /// Whether this is the final chunk.
        done: bool,
    },
    /// A flow completed execution.
    FlowCompleted {
        flow_id: Uuid,
        trace_id: Uuid,
        duration_ms: u64,
    },
    /// A flow failed.
    FlowError {
        flow_id: Uuid,
        trace_id: Uuid,
        error: String,
    },
    /// An execution was cancelled (flow stopped, or its caller gave up, e.g.
    /// a webhook timeout). Terminal, like `FlowCompleted` and `FlowError`.
    FlowStopped {
        flow_id: Uuid,
        trace_id: Uuid,
        duration_ms: u64,
    },
}

impl EngineEvent {
    /// Returns the id of the flow this event belongs to.
    ///
    /// Used to route events to the right client (e.g. per-user WebSocket
    /// filtering) without matching every variant at the call site.
    pub fn flow_id(&self) -> Uuid {
        match self {
            EngineEvent::FlowStarted { flow_id, .. }
            | EngineEvent::NodeStarted { flow_id, .. }
            | EngineEvent::NodeCompleted { flow_id, .. }
            | EngineEvent::NodeSkipped { flow_id, .. }
            | EngineEvent::NodeError { flow_id, .. }
            | EngineEvent::MessageSent { flow_id, .. }
            | EngineEvent::StreamChunk { flow_id, .. }
            | EngineEvent::FlowCompleted { flow_id, .. }
            | EngineEvent::FlowError { flow_id, .. }
            | EngineEvent::FlowStopped { flow_id, .. } => *flow_id,
        }
    }
}

/// Trait implemented by all executable nodes.
/// Native nodes implement it directly;
/// WASM nodes implement it via the z8run-runtime.
#[async_trait::async_trait]
pub trait NodeExecutor: Send + Sync {
    /// Processes a message and returns zero or more output messages.
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>>;

    /// Initializes the node with its configuration.
    async fn configure(&mut self, config: serde_json::Value) -> Z8Result<()>;

    /// Validates the configuration before execution.
    async fn validate(&self) -> Z8Result<()>;

    /// Cleanup when stopping the node.
    async fn shutdown(&self) -> Z8Result<()> {
        Ok(())
    }

    /// Optionally provides an event emitter for streaming.
    /// Default implementation does nothing.
    fn set_event_emitter(&mut self, _tx: broadcast::Sender<EngineEvent>) {}

    /// Returns the name of the node type.
    fn node_type(&self) -> &str;
}

/// Cooperative cancellation handle for a running flow.
///
/// Combines an atomic flag (for cheap polling and to cover subscribers that
/// register after cancellation) with a [`Notify`] (to wake an awaiting driver
/// immediately when cancellation fires). `tokio-util`'s `CancellationToken` is
/// not a dependency of this crate, so we implement the equivalent semantics
/// with the primitives already available in `tokio`.
#[derive(Clone)]
struct CancelHandle {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelHandle {
    fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    /// Requests cancellation and wakes any driver awaiting [`Self::cancelled`].
    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Returns whether cancellation has been requested.
    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Resolves as soon as cancellation has been requested.
    async fn cancelled(&self) {
        loop {
            // Register interest BEFORE checking the flag so a `cancel()` that
            // races between the check and the await cannot be missed
            // (`notify_waiters` does not store a permit for future waiters).
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

/// Execution state of one running execution of a flow.
struct ActiveFlow {
    /// Flow this execution belongs to.
    flow_id: Uuid,
    _flow: Flow,
    _plan: ExecutionPlan,
    status: FlowStatus,
    /// Handle used by [`FlowEngine::stop`] to cancel the running driver task.
    cancel: CancelHandle,
}

/// z8run flow execution engine.
pub struct FlowEngine {
    /// Executions in progress, keyed by trace id. A flow can run several times
    /// concurrently (e.g. parallel webhook calls), so keying by flow id would
    /// let executions overwrite and remove each other's entries.
    active_flows: Arc<RwLock<HashMap<Uuid, ActiveFlow>>>,
    /// Broadcast channel to emit engine events.
    event_tx: broadcast::Sender<EngineEvent>,
    /// Registry of node executors by type.
    node_registry: Arc<RwLock<HashMap<String, Arc<dyn NodeExecutorFactory>>>>,
    /// Channel buffer size between nodes.
    default_buffer_size: usize,
}

/// Factory that creates NodeExecutor instances for a node type.
#[async_trait::async_trait]
pub trait NodeExecutorFactory: Send + Sync {
    /// Creates a new executor instance with the given configuration.
    async fn create(&self, config: serde_json::Value) -> Z8Result<Box<dyn NodeExecutor>>;
    /// Returns the node type that this factory produces.
    fn node_type(&self) -> &str;
}

/// Returns the longest prefix of `s` that is at most `max` bytes and ends on
/// a UTF-8 character boundary, so slicing never splits a multibyte char (A-07).
fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Keys whose values are secrets and must never appear in previews. Compared
/// case-insensitively with `-` normalized to `_`, by EXACT name so that fields
/// like `total_tokens` or `max_tokens` are not over-redacted.
const SENSITIVE_PREVIEW_KEYS: &[&str] = &[
    "authorization",
    "proxy_authorization",
    "cookie",
    "set_cookie",
    "x_api_key",
    "api_key",
    "apikey",
    "x_auth_token",
    "auth_token",
    "authtoken",
    "password",
    "passwd",
    "secret",
    "client_secret",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "private_key",
    "x_signature",
    "x_hub_signature",
    "x_hub_signature_256",
];

fn is_sensitive_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace('-', "_");
    SENSITIVE_PREVIEW_KEYS.contains(&normalized.as_str())
}

/// `scheme://user:password@` → `scheme://user:***@`.
static URL_USERINFO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://[^\s/:@]+):[^\s/@]+@").unwrap()
});

/// Values of secret-bearing query parameters (`?token=...&api_key=...`).
static SECRET_QUERY_PARAM: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)([?&](?:token|access_token|api_key|apikey|key|secret|password|signature|sig|auth)=)[^&\s#]*",
    )
    .unwrap()
});

/// Returns a copy of `value` with secrets removed, for previews only (A-09).
///
/// Previews reach the UI through engine events, so headers such as
/// `Authorization`/`Cookie` and credentials embedded in URLs are masked here.
/// The functional payload that nodes pass along is never modified.
fn redact_preview(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let redacted = if is_sensitive_key(k) {
                        Value::String("[REDACTED]".to_string())
                    } else {
                        redact_preview(v)
                    };
                    (k.clone(), redacted)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_preview).collect()),
        Value::String(s) => {
            let s = URL_USERINFO.replace_all(s, "$1:***@");
            Value::String(SECRET_QUERY_PARAM.replace_all(&s, "$1***").into_owned())
        }
        other => other.clone(),
    }
}

/// Builds the UI preview of a payload: secrets redacted, then size-bounded.
fn truncate_payload(value: &serde_json::Value) -> serde_json::Value {
    let redacted = redact_preview(value);
    truncate_redacted(&redacted)
}

/// Truncate a JSON payload for UI preview (max ~500 chars).
/// Deeply nested objects get replaced with a summary.
fn truncate_redacted(value: &serde_json::Value) -> serde_json::Value {
    let s = value.to_string();
    if s.len() <= 500 {
        return value.clone();
    }
    // For large payloads, show top-level keys with truncated values
    if let serde_json::Value::Object(map) = value {
        let mut preview = serde_json::Map::new();
        for (k, v) in map.iter().take(10) {
            let vs = v.to_string();
            if vs.len() > 100 {
                preview.insert(
                    k.clone(),
                    serde_json::Value::String(format!("{}...", truncate_utf8(&vs, 97))),
                );
            } else {
                preview.insert(k.clone(), v.clone());
            }
        }
        if map.len() > 10 {
            preview.insert(
                "_truncated".to_string(),
                serde_json::Value::String(format!("...and {} more keys", map.len() - 10)),
            );
        }
        serde_json::Value::Object(preview)
    } else {
        // For non-objects, just truncate the string
        serde_json::Value::String(format!("{}...", truncate_utf8(&s, 497)))
    }
}

type MessageSender = mpsc::Sender<FlowMessage>;
type MessageReceiver = mpsc::Receiver<FlowMessage>;

enum OutboundMailbox {
    Single(MessageSender),
    Merge([MessageSender; 2]),
}

impl OutboundMailbox {
    fn route(&self, edge: &crate::flow::Edge, source_type: &str) -> Option<MessageRoute> {
        let (sender, strict_port) = match self {
            Self::Single(sender) => (sender, false),
            Self::Merge(senders) => (&senders[merge_append::input_index(&edge.to_port)?], true),
        };
        let agent = source_type == "ai-agent";
        Some(MessageRoute {
            // Older imported Agent nodes sometimes declare a generic output.
            // It may carry a response, but must never receive a tool request.
            from_port: if agent && edge.from_port == "output" {
                "response".to_owned()
            } else {
                edge.from_port.clone()
            },
            to_node: edge.to_node,
            sender: sender.clone(),
            strict_port: strict_port || agent,
        })
    }
}

enum InboundMailbox {
    Single(MessageReceiver),
    Merge {
        first: Option<MessageReceiver>,
        second: MessageReceiver,
    },
}

impl InboundMailbox {
    fn new(capacity: usize, merge: bool) -> (OutboundMailbox, Self) {
        let (sender, receiver) = mpsc::channel(capacity);
        if merge {
            let (sender_2, receiver_2) = mpsc::channel(capacity);
            (
                OutboundMailbox::Merge([sender, sender_2]),
                Self::Merge {
                    first: Some(receiver),
                    second: receiver_2,
                },
            )
        } else {
            (OutboundMailbox::Single(sender), Self::Single(receiver))
        }
    }

    async fn recv(&mut self) -> Option<FlowMessage> {
        match self {
            Self::Single(receiver) => receiver.recv().await,
            Self::Merge { first, second } => {
                if let Some(receiver) = first.as_mut() {
                    if let Some(msg) = receiver.recv().await {
                        return Some(msg);
                    }
                    *first = None;
                }
                second.recv().await
            }
        }
    }
}

struct MessageRoute {
    from_port: String,
    to_node: Uuid,
    sender: MessageSender,
    // A fan-in must never treat an unmatched source port as an input. In
    // particular, an inactive If branch connected to Merge stays empty.
    strict_port: bool,
}

/// Routes a node's output messages to its downstream channels, emitting a
/// `MessageSent` event per delivery. A message goes to a target when its
/// `source_port` matches the edge's port, or when the node has a single
/// ordinary outgoing channel (the legacy pass-through case). Error outputs
/// require an explicit error edge; an unhandled error fails the execution.
fn dispatch_outputs(
    messages: &[FlowMessage],
    out_channels: &[MessageRoute],
    event_tx: &broadcast::Sender<EngineEvent>,
    flow_id: Uuid,
    node_id: Uuid,
) -> Z8Result<()> {
    // Validate the batch before forwarding anything. Do not expose arbitrary
    // provider error bodies through persisted history or workflow events.
    if messages.iter().any(|msg| msg.source_port == "error")
        && !out_channels.iter().any(|route| route.from_port == "error")
    {
        let message = "Unhandled error output; connect the node's error port".to_string();
        let _ = event_tx.send(EngineEvent::NodeError {
            flow_id,
            node_id,
            error: message.clone(),
        });
        return Err(Z8Error::NodeExecution { node_id, message });
    }

    for msg in messages {
        for route in out_channels {
            let legacy_pass_through = !route.strict_port
                && out_channels.len() == 1
                && msg.source_port != "error"
                && route.from_port != "error";
            if msg.source_port == route.from_port || legacy_pass_through {
                // This run completes the producing step before scheduling
                // the receiver. A full buffer cannot drain while we wait.
                let permit = match route.sender.try_reserve() {
                    Ok(permit) => permit,
                    Err(mpsc::error::TrySendError::Full(())) => {
                        let message = "Downstream buffer capacity exceeded".to_string();
                        let _ = event_tx.send(EngineEvent::NodeError {
                            flow_id,
                            node_id,
                            error: message.clone(),
                        });
                        return Err(Z8Error::NodeExecution { node_id, message });
                    }
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        warn!("Channel closed when sending to node {}", route.to_node);
                        continue;
                    }
                };
                permit.send(msg.clone());
                let _ = event_tx.send(EngineEvent::MessageSent {
                    flow_id,
                    from_node: node_id,
                    to_node: route.to_node,
                    message_id: msg.id,
                    payload_preview: Some(truncate_payload(&msg.payload)),
                });
            }
        }
    }
    Ok(())
}

impl FlowEngine {
    /// Creates a new flow engine.
    pub fn new() -> Self {
        let (event_tx, _) = broadcast::channel(1024);
        Self {
            active_flows: Arc::new(RwLock::new(HashMap::new())),
            event_tx,
            node_registry: Arc::new(RwLock::new(HashMap::new())),
            default_buffer_size: 256,
        }
    }

    /// Configures the backpressure buffer size.
    pub fn with_buffer_size(mut self, size: usize) -> Self {
        self.default_buffer_size = size;
        self
    }

    /// Registers a node factory for a specific type.
    pub async fn register_node_type(&self, factory: Arc<dyn NodeExecutorFactory>) {
        let node_type = factory.node_type().to_string();
        info!(node_type = %node_type, "Registering node type");
        self.node_registry.write().await.insert(node_type, factory);
    }

    /// Is this node type registered?
    ///
    /// Built-in types are a compile-time list, but WASM plugins only exist at
    /// runtime — anything validating a flow has to ask the engine rather than
    /// consult a hardcoded array, or a perfectly loadable plugin is rejected as
    /// unsupported.
    pub async fn has_node_type(&self, node_type: &str) -> bool {
        self.node_registry.read().await.contains_key(node_type)
    }

    /// Every registered node type, sorted. For diagnostics and for error
    /// messages that should tell the caller what IS available.
    pub async fn registered_node_types(&self) -> Vec<String> {
        let mut types: Vec<String> = self.node_registry.read().await.keys().cloned().collect();
        types.sort();
        types
    }

    /// Subscribes to engine events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent> {
        self.event_tx.subscribe()
    }

    /// Compiles and executes a flow.
    #[instrument(skip(self, flow), fields(flow_id = %flow.id, flow_name = %flow.name))]
    pub async fn execute(&self, flow: Flow) -> Z8Result<Uuid> {
        self.execute_with_trigger(flow, None).await
    }

    /// Compiles and executes a flow with an optional trigger message.
    /// When `trigger_msg` is provided, root nodes receive it instead of generating a default one.
    #[instrument(skip(self, flow, trigger_msg), fields(flow_id = %flow.id, flow_name = %flow.name))]
    pub async fn execute_with_trigger(
        &self,
        flow: Flow,
        trigger_msg: Option<FlowMessage>,
    ) -> Z8Result<Uuid> {
        self.execute_inner(flow, trigger_msg, false, None, None, None)
            .await
    }

    /// Starts a fresh run only if the flow has no active execution.
    pub async fn execute_if_idle(&self, flow: Flow) -> Z8Result<Uuid> {
        self.execute_inner(flow, None, true, None, None, None).await
    }

    /// Starts a webhook execution with the handler selected from its published snapshot.
    pub async fn execute_webhook(
        &self,
        flow: Flow,
        trigger: FlowMessage,
        failure_handler: Option<FailureHandlerRef>,
    ) -> Z8Result<Uuid> {
        self.execute_inner(flow, Some(trigger), false, failure_handler, None, None)
            .await
    }

    /// Starts a webhook with a private signal delivered only if this run fails.
    /// Clean completion and cancellation drop the signal without sending.
    pub async fn execute_webhook_with_failure_signal(
        &self,
        flow: Flow,
        trigger: FlowMessage,
        failure_handler: Option<FailureHandlerRef>,
        failed: oneshot::Sender<()>,
    ) -> Z8Result<Uuid> {
        self.execute_inner(
            flow,
            Some(trigger),
            false,
            failure_handler,
            None,
            Some(failed),
        )
        .await
    }

    /// Starts a handler execution without any downstream failure handler.
    pub async fn execute_handler_if_idle(
        &self,
        flow: Flow,
        trigger: FlowMessage,
    ) -> Z8Result<Uuid> {
        self.execute_inner(flow, Some(trigger), true, None, None, None)
            .await
    }

    /// Execute a manual queue job using its durable ID as the execution trace.
    pub async fn execute_job_if_idle(&self, flow: Flow, job_id: Uuid) -> Z8Result<Uuid> {
        self.execute_manual_with_trace_if_idle(flow, job_id).await
    }

    /// Execute an input-free manual run with a trace reserved by its caller.
    pub async fn execute_manual_with_trace_if_idle(
        &self,
        flow: Flow,
        trace: Uuid,
    ) -> Z8Result<Uuid> {
        self.execute_inner(flow, None, true, None, Some(trace), None)
            .await
    }

    async fn execute_inner(
        &self,
        flow: Flow,
        trigger_msg: Option<FlowMessage>,
        require_idle: bool,
        failure_handler: Option<FailureHandlerRef>,
        trace_override: Option<Uuid>,
        failed: Option<oneshot::Sender<()>>,
    ) -> Z8Result<Uuid> {
        let trace_id = trace_override
            .or_else(|| trigger_msg.as_ref().map(|m| m.trace_id))
            .unwrap_or_else(Uuid::now_v7);
        let flow_id = flow.id;

        info!("Compiling execution plan");
        let plan = ExecutionPlan::compile(&flow)?;
        info!(
            steps = plan.depth(),
            parallelism = plan.max_parallelism(),
            nodes = plan.total_nodes,
            "Execution plan compiled"
        );

        // Cancellation handle shared between the registered flow and the driver
        // task; `stop()` triggers it to cancel execution (FUNC-004).
        let cancel = CancelHandle::new();

        // Register flow as active
        {
            let mut active = self.active_flows.write().await;
            if require_idle && active.values().any(|existing| existing.flow_id == flow_id) {
                return Err(Z8Error::FlowNotRunnable {
                    flow_id,
                    status: "running".to_string(),
                });
            }
            active.insert(
                trace_id,
                ActiveFlow {
                    flow_id,
                    _flow: flow.clone(),
                    _plan: plan.clone(),
                    status: FlowStatus::Running,
                    cancel: cancel.clone(),
                },
            );
        }

        // Emit startup event
        let _ = self.event_tx.send(EngineEvent::FlowStarted {
            flow_id,
            trace_id,
            has_trigger_payload: trigger_msg.is_some(),
            failure_handler,
        });

        let engine = self.clone_refs();
        let flow_clone = flow.clone();

        // Execute in background
        tokio::spawn(async move {
            let start = std::time::Instant::now();

            let result = engine
                .execute_plan(&flow_clone, &plan, trace_id, trigger_msg.as_ref(), &cancel)
                .await;

            if cancel.is_cancelled() {
                // Stopped by the user or by a caller that gave up (webhook
                // timeout). `stop()`/`cancel_execution()` already set the
                // status to `Stopped`; don't override it with Completed/Error,
                // but do emit a terminal event so the execution history
                // doesn't show it as running forever (R-02). The entry is
                // still removed below (FUNC-005).
                info!(flow_id = %flow_id, "Flow execution cancelled");
                let _ = engine.event_tx.send(EngineEvent::FlowStopped {
                    flow_id,
                    trace_id,
                    duration_ms: start.elapsed().as_millis() as u64,
                });
            } else {
                match result {
                    Ok(()) => {
                        let duration_ms = start.elapsed().as_millis() as u64;
                        info!(duration_ms, "Flow completed successfully");
                        let _ = engine.event_tx.send(EngineEvent::FlowCompleted {
                            flow_id,
                            trace_id,
                            duration_ms,
                        });
                        engine
                            .set_execution_status(trace_id, FlowStatus::Completed)
                            .await;
                    }
                    Err(e) => {
                        error!(error = %e, "Flow failed");
                        if let Some(failed) = failed {
                            let _ = failed.send(());
                        }
                        let _ = engine.event_tx.send(EngineEvent::FlowError {
                            flow_id,
                            trace_id,
                            error: e.to_string(),
                        });
                        engine
                            .set_execution_status(trace_id, FlowStatus::Error)
                            .await;
                    }
                }
            }

            // FUNC-005: the flow has reached a terminal state (completed,
            // errored, or cancelled) and all terminal events have already been
            // broadcast. Remove it from the active set so the map does not grow
            // unbounded and `active_flow_ids()` reports only genuinely-active
            // flows.
            engine.remove_execution(trace_id).await;
        });

        Ok(trace_id)
    }

    /// Executes the plan step by step.
    async fn execute_plan(
        &self,
        flow: &Flow,
        plan: &ExecutionPlan,
        trace_id: Uuid,
        trigger_msg: Option<&FlowMessage>,
        cancel: &CancelHandle,
    ) -> Z8Result<()> {
        // Communication channels between nodes: node_id -> sender
        let mut channels = HashMap::new();
        let mut receivers = HashMap::new();

        // Determine which nodes have incoming edges (non-root nodes)
        let nodes_with_incoming: std::collections::HashSet<Uuid> =
            flow.edges.iter().map(|e| e.to_node).collect();

        // Create channels ONLY for nodes that have incoming edges.
        // Root nodes (no incoming edges) won't get a receiver,
        // so they'll take the "generate trigger message" path.
        for node in &flow.nodes {
            if node.enabled && nodes_with_incoming.contains(&node.id) {
                let (tx, rx) = InboundMailbox::new(
                    flow.config.buffer_size.max(self.default_buffer_size),
                    node.node_type.0 == merge_append::NODE_TYPE,
                );
                channels.insert(node.id, tx);
                receivers.insert(node.id, rx);
            }
        }

        // Execute each step of the plan
        for step in &plan.steps {
            // FUNC-004: stop scheduling further nodes once cancellation is
            // requested. Returning early leaves the flow un-completed; the
            // driver task observes `cancel.is_cancelled()` and keeps the
            // user-set `Stopped` status.
            if cancel.is_cancelled() {
                warn!(
                    flow_id = %flow.id,
                    step = step.step,
                    "Flow cancelled; not scheduling further steps"
                );
                return Ok(());
            }

            debug!(
                step = step.step,
                nodes = step.node_ids.len(),
                "Executing step"
            );

            let mut tasks = tokio::task::JoinSet::new();

            for &node_id in &step.node_ids {
                let node = flow.find_node(node_id).ok_or(Z8Error::NodeNotFound {
                    flow_id: flow.id,
                    node_id,
                })?;

                let flow_id = flow.id;
                let event_tx = self.event_tx.clone();
                let node_type_str = node.node_type.0.clone();
                let node_config = node.config.clone();

                // Every enabled predecessor has already finished because
                // this node is in a later topological stage. Close its inbox
                // now, not when the first predecessor finishes: a deeper
                // parallel branch still needs its sender in earlier stages.
                channels.remove(&node_id);
                let mut rx = receivers.remove(&node_id);

                // Get the senders for target nodes
                let outgoing = flow.outgoing_edges(node_id);
                let out_channels: Vec<MessageRoute> = outgoing
                    .iter()
                    .filter_map(|edge| channels.get(&edge.to_node)?.route(edge, &node_type_str))
                    .collect();

                let registry = self.node_registry.clone();
                let trigger_clone = trigger_msg.cloned();

                tasks.spawn(async move {
                    let start = std::time::Instant::now();

                    // First output payload, captured for the UI preview.
                    let mut output_preview = None;

                    if let Some(ref mut receiver) = rx {
                        // FUNC-007: process EVERY message this node received, not
                        // just the first. Because nodes run in topological steps,
                        // all upstream senders are already dropped by the time this
                        // node runs, so the channel drains and closes without
                        // blocking. A node with several incoming edges therefore
                        // fires once per message instead of silently discarding all
                        // but the first.
                        let Some(first_msg) = receiver.recv().await else {
                            // Channel closed with no message: inactive branch.
                            debug!(node_id = %node_id, "Node skipped (no message received)");
                            let _ = event_tx.send(EngineEvent::NodeSkipped { flow_id, node_id });
                            return Ok(());
                        };

                        let _ = event_tx.send(EngineEvent::NodeStarted { flow_id, node_id });

                        let reg = registry.read().await;
                        let factory = reg.get(&node_type_str).ok_or_else(|| {
                            Z8Error::Internal(format!(
                                "No executor registered for type '{}'",
                                node_type_str
                            ))
                        })?;
                        let mut executor = factory.create(node_config).await?;
                        executor.set_event_emitter(event_tx.clone());

                        let mut next = Some(first_msg);
                        while let Some(mut msg) = next {
                            if node_type_str == merge_append::NODE_TYPE {
                                msg.source_node = node_id;
                            }
                            let outputs = executor.process(msg).await?;
                            if output_preview.is_none() {
                                output_preview =
                                    outputs.first().map(|m| truncate_payload(&m.payload));
                            }
                            dispatch_outputs(&outputs, &out_channels, &event_tx, flow_id, node_id)?;
                            next = receiver.recv().await;
                        }
                    } else {
                        // Root node: always processes a single trigger message.
                        let _ = event_tx.send(EngineEvent::NodeStarted { flow_id, node_id });

                        let reg = registry.read().await;
                        let factory = reg.get(&node_type_str).ok_or_else(|| {
                            Z8Error::Internal(format!(
                                "No executor registered for type '{}'",
                                node_type_str
                            ))
                        })?;
                        let mut executor = factory.create(node_config).await?;
                        executor.set_event_emitter(event_tx.clone());

                        let root_msg = if let Some(ref tmsg) = trigger_clone {
                            let mut m = tmsg.clone();
                            m.source_node = node_id;
                            m
                        } else {
                            FlowMessage::new(
                                node_id,
                                "trigger",
                                serde_json::json!({"triggered": true}),
                                trace_id,
                            )
                        };
                        let outputs = executor.process(root_msg).await?;
                        output_preview = outputs.first().map(|m| truncate_payload(&m.payload));
                        dispatch_outputs(&outputs, &out_channels, &event_tx, flow_id, node_id)?;
                    }

                    let duration_us = start.elapsed().as_micros() as u64;
                    let _ = event_tx.send(EngineEvent::NodeCompleted {
                        flow_id,
                        node_id,
                        duration_us,
                        output_preview,
                    });

                    Ok::<(), Z8Error>(())
                });
            }

            // Drain this step before scheduling the next. If any node fails,
            // abort and join its siblings before reporting the run as failed,
            // so a retry cannot overlap detached work from this step.
            while !tasks.is_empty() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        tasks.shutdown().await;
                        return Ok(());
                    }
                    result = tasks.join_next() => match result {
                        Some(Ok(Ok(()))) => {}
                        Some(Ok(Err(error))) => {
                            tasks.shutdown().await;
                            return Err(error);
                        }
                        Some(Err(error)) => {
                            tasks.shutdown().await;
                            return Err(Z8Error::Internal(format!("Task panicked: {}", error)));
                        }
                        None => break,
                    }
                }
            }
        }

        Ok(())
    }

    /// Stops the execution of a flow.
    ///
    /// In addition to marking the flow `Stopped`, this triggers the flow's
    /// cancellation handle so the running driver task stops scheduling new
    /// nodes and aborts any in-flight ones (FUNC-004). The driver task then
    /// removes the flow from the active set (FUNC-005).
    pub async fn stop(&self, flow_id: Uuid) -> Z8Result<()> {
        // Cancel EVERY in-flight execution of this flow, not just the latest.
        // `cancel()` only flips an atomic flag and notifies, so holding the
        // write lock here cannot deadlock against the driver's removal.
        let mut cancelled = 0;
        for af in self.active_flows.write().await.values_mut() {
            if af.flow_id == flow_id {
                af.cancel.cancel();
                af.status = FlowStatus::Stopped;
                cancelled += 1;
            }
        }
        info!(flow_id = %flow_id, executions = cancelled, "Flow stopped");
        Ok(())
    }

    /// Cancels a single execution by trace id (e.g. when its webhook caller
    /// timed out). Returns `false` if it had already finished.
    pub async fn cancel_execution(&self, trace_id: Uuid) -> bool {
        match self.active_flows.write().await.get_mut(&trace_id) {
            Some(af) => {
                af.cancel.cancel();
                af.status = FlowStatus::Stopped;
                true
            }
            None => false,
        }
    }

    /// Returns the state of an active flow.
    pub async fn flow_status(&self, flow_id: Uuid) -> Option<FlowStatus> {
        self.active_flows
            .read()
            .await
            .values()
            .find(|af| af.flow_id == flow_id)
            .map(|af| af.status.clone())
    }

    /// Returns the IDs of flows with at least one execution in progress.
    pub async fn active_flow_ids(&self) -> Vec<Uuid> {
        let active = self.active_flows.read().await;
        let ids: std::collections::HashSet<Uuid> = active.values().map(|af| af.flow_id).collect();
        ids.into_iter().collect()
    }

    async fn set_execution_status(&self, trace_id: Uuid, status: FlowStatus) {
        if let Some(af) = self.active_flows.write().await.get_mut(&trace_id) {
            af.status = status;
        }
    }

    /// Removes a flow from the active set once it has reached a terminal state
    /// (FUNC-005). Called by the driver task after all terminal events have
    /// been emitted.
    async fn remove_execution(&self, trace_id: Uuid) {
        self.active_flows.write().await.remove(&trace_id);
    }

    fn clone_refs(&self) -> Self {
        Self {
            active_flows: Arc::clone(&self.active_flows),
            event_tx: self.event_tx.clone(),
            node_registry: Arc::clone(&self.node_registry),
            default_buffer_size: self.default_buffer_size,
        }
    }
}

impl Default for FlowEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{Node, PortType};
    use std::time::Duration;

    /// A trivial single-node flow whose root "debug" node runs to completion.
    fn trivial_flow() -> Flow {
        let mut flow = Flow::new("Cleanup Test Flow");
        let debug = Node::new("Debug", "debug").with_input("input", PortType::Any);
        flow.add_node(debug);
        flow
    }

    #[tokio::test]
    async fn unmatched_error_output_fails_before_forwarding_other_outputs() {
        let flow_id = Uuid::now_v7();
        let node_id = Uuid::now_v7();
        let sink_id = Uuid::now_v7();
        let trace = Uuid::now_v7();
        let (events, _) = broadcast::channel(8);
        let (tx, mut rx) = mpsc::channel(8);
        let outputs = [
            FlowMessage::new(node_id, "response", serde_json::json!("ok"), trace),
            FlowMessage::new(
                node_id,
                "error",
                serde_json::json!("private details"),
                trace,
            ),
        ];
        let err = dispatch_outputs(
            &outputs,
            &[MessageRoute {
                from_port: "response".into(),
                to_node: sink_id,
                sender: tx,
                strict_port: false,
            }],
            &events,
            flow_id,
            node_id,
        )
        .unwrap_err();
        assert!(matches!(err, Z8Error::NodeExecution { node_id: id, .. } if id == node_id));
        assert!(!err.to_string().contains("private details"));
        assert!(rx.try_recv().is_err());
        assert!(dispatch_outputs(&outputs, &[], &events, flow_id, node_id).is_err());
    }

    #[tokio::test]
    async fn successful_output_cannot_take_the_only_error_edge() {
        let flow_id = Uuid::now_v7();
        let node_id = Uuid::now_v7();
        let sink_id = Uuid::now_v7();
        let (events, _) = broadcast::channel(8);
        let (tx, mut rx) = mpsc::channel(8);
        let output = FlowMessage::new(node_id, "response", serde_json::Value::Null, Uuid::now_v7());
        dispatch_outputs(
            &[output],
            &[MessageRoute {
                from_port: "error".into(),
                to_node: sink_id,
                sender: tx,
                strict_port: false,
            }],
            &events,
            flow_id,
            node_id,
        )
        .unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn agent_tool_call_never_leaks_into_response_only_branch() {
        use crate::flow::Edge;
        let flow_id = Uuid::now_v7();
        let agent = Uuid::now_v7();
        let sink = Uuid::now_v7();
        let trace = Uuid::now_v7();
        let (events, _) = broadcast::channel(8);
        for response_port in ["response", "output"] {
            let (tx, mut rx) = mpsc::channel(4);
            let route = OutboundMailbox::Single(tx)
                .route(&Edge::new(agent, response_port, sink, "input"), "ai-agent")
                .unwrap();
            let tool_call = FlowMessage::new(
                agent,
                "tool_call",
                serde_json::json!({"tool_name":"lookup"}),
                trace,
            );
            dispatch_outputs(&[tool_call], &[route], &events, flow_id, agent).unwrap();
            assert!(rx.try_recv().is_err());
        }
        for (edge_port, message_port) in [
            ("response", "response"),
            ("output", "response"),
            ("tool_call", "tool_call"),
            ("error", "error"),
        ] {
            let (tx, mut rx) = mpsc::channel(4);
            let route = OutboundMailbox::Single(tx)
                .route(&Edge::new(agent, edge_port, sink, "input"), "ai-agent")
                .unwrap();
            let msg = FlowMessage::new(agent, message_port, serde_json::Value::Null, trace);
            dispatch_outputs(&[msg], &[route], &events, flow_id, agent).unwrap();
            assert_eq!(rx.try_recv().unwrap().source_port, message_port);
        }
    }

    /// FUNC-005: once a flow reaches a terminal state it must be removed from
    /// the active set, so `active_flow_ids()` never reports historical runs.
    #[tokio::test]
    async fn completed_flow_is_removed_from_active_set() {
        let engine = FlowEngine::new();
        engine
            .register_node_type(Arc::new(crate::nodes::debug::DebugNodeFactory))
            .await;

        let flow = trivial_flow();
        let flow_id = flow.id;
        let mut events = engine.subscribe_events();

        engine.execute(flow).await.unwrap();

        // Wait until the flow reaches a terminal event.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Ok(EngineEvent::FlowCompleted { flow_id: fid, .. })
                    | Ok(EngineEvent::FlowError { flow_id: fid, .. })
                        if fid == flow_id =>
                    {
                        break
                    }
                    _ => continue,
                }
            }
        })
        .await
        .expect("flow did not reach a terminal state in time");

        // The terminal event is emitted just before the entry is removed, so
        // allow the driver task a brief moment to run the removal.
        let removed = tokio::time::timeout(Duration::from_secs(5), async {
            while engine.active_flow_ids().await.contains(&flow_id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;

        assert!(
            removed.is_ok(),
            "completed flow was not removed from active_flows"
        );
        assert!(
            !engine.active_flow_ids().await.contains(&flow_id),
            "active_flow_ids still reports a completed flow"
        );
    }

    #[derive(Clone)]
    struct StepFailureProbe {
        entered: Arc<tokio::sync::Notify>,
        cleanup: Arc<AtomicBool>,
        fails: bool,
    }

    #[async_trait::async_trait]
    impl NodeExecutorFactory for StepFailureProbe {
        async fn create(&self, _: serde_json::Value) -> Z8Result<Box<dyn NodeExecutor>> {
            Ok(Box::new(self.clone()))
        }

        fn node_type(&self) -> &str {
            if self.fails {
                "failure-probe"
            } else {
                "pending-probe"
            }
        }
    }

    #[async_trait::async_trait]
    impl NodeExecutor for StepFailureProbe {
        async fn process(&self, _: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
            if self.fails {
                self.entered.notified().await;
                return Err(Z8Error::Internal("intentional test failure".into()));
            }
            struct MarkCleanup<'a>(&'a AtomicBool);
            impl Drop for MarkCleanup<'_> {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _cleanup = MarkCleanup(&self.cleanup);
            self.entered.notify_one();
            std::future::pending().await
        }

        async fn configure(&mut self, _: serde_json::Value) -> Z8Result<()> {
            Ok(())
        }
        async fn validate(&self) -> Z8Result<()> {
            Ok(())
        }
        fn node_type(&self) -> &str {
            NodeExecutorFactory::node_type(self)
        }
    }

    #[tokio::test]
    async fn failed_step_joins_cancelled_siblings_before_reporting_failure() {
        let engine = FlowEngine::new();
        let entered = Arc::new(tokio::sync::Notify::new());
        let cleanup = Arc::new(AtomicBool::new(false));
        for fails in [true, false] {
            engine
                .register_node_type(Arc::new(StepFailureProbe {
                    entered: entered.clone(),
                    cleanup: cleanup.clone(),
                    fails,
                }))
                .await;
        }
        let mut flow = Flow::new("Concurrent step");
        flow.add_node(Node::new("Failure", "failure-probe"));
        flow.add_node(Node::new("Pending", "pending-probe"));
        let mut events = engine.subscribe_events();
        let trace = engine.execute(flow).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(events.recv().await.unwrap(), EngineEvent::FlowError { trace_id, .. } if trace == trace_id) {
                    assert!(cleanup.load(std::sync::atomic::Ordering::SeqCst), "failed before pending sibling was cancelled");
                    break;
                }
            }
        }).await.expect("no flow failure with concurrent pending sibling");
    }

    /// FUNC-004: the cancellation primitive must wake a driver already awaiting
    /// `cancelled()`, even when `cancel()` races with the awaiter registering.
    /// (A deterministic test of the primitive; end-to-end cancellation of an
    /// in-flight external call is timing-dependent and intentionally not
    /// asserted here.)
    #[tokio::test]
    async fn cancel_handle_wakes_awaiter() {
        let handle = CancelHandle::new();
        assert!(!handle.is_cancelled());

        let awaiter = {
            let h = handle.clone();
            tokio::spawn(async move { h.cancelled().await })
        };

        // Give the awaiter a chance to register, then request cancellation.
        tokio::task::yield_now().await;
        handle.cancel();
        assert!(handle.is_cancelled());

        tokio::time::timeout(Duration::from_secs(1), awaiter)
            .await
            .expect("cancelled() did not resolve after cancel()")
            .expect("awaiter task panicked");
    }

    /// FUNC-007: a node with several incoming edges must process EVERY message,
    /// not just the first. Two root nodes fan into `C`, which forwards to `D`;
    /// `C` must therefore emit two outgoing messages (one per input), proving
    /// both inputs were consumed rather than one silently dropped.
    #[tokio::test]
    async fn multi_input_node_processes_every_message() {
        use crate::flow::Edge;

        let engine = FlowEngine::new();
        engine
            .register_node_type(Arc::new(crate::nodes::debug::DebugNodeFactory))
            .await;

        let mut flow = Flow::new("Fan-in Flow");
        let a = Node::new("A", "debug").with_output("output", PortType::Any);
        let b = Node::new("B", "debug").with_output("output", PortType::Any);
        let c = Node::new("C", "debug")
            .with_input("input", PortType::Any)
            .with_output("output", PortType::Any);
        let d = Node::new("D", "debug").with_input("input", PortType::Any);
        let (a_id, b_id, c_id, d_id) = (a.id, b.id, c.id, d.id);
        flow.add_node(a);
        flow.add_node(b);
        flow.add_node(c);
        flow.add_node(d);
        flow.edges.push(Edge::new(a_id, "output", c_id, "input"));
        flow.edges.push(Edge::new(b_id, "output", c_id, "input"));
        flow.edges.push(Edge::new(c_id, "output", d_id, "input"));

        let flow_id = flow.id;
        let mut events = engine.subscribe_events();
        engine.execute(flow).await.unwrap();

        // Count the messages C forwarded to D, up to flow completion.
        let from_c = tokio::time::timeout(Duration::from_secs(5), async {
            let mut count = 0;
            loop {
                match events.recv().await {
                    Ok(EngineEvent::MessageSent { from_node, .. }) if from_node == c_id => {
                        count += 1;
                    }
                    Ok(EngineEvent::FlowCompleted { flow_id: fid, .. })
                    | Ok(EngineEvent::FlowError { flow_id: fid, .. })
                        if fid == flow_id =>
                    {
                        break count;
                    }
                    _ => continue,
                }
            }
        })
        .await
        .expect("flow did not complete in time");

        assert_eq!(
            from_c, 2,
            "fan-in node forwarded {from_c} of 2 inputs (must process every message)"
        );
    }

    /// A-07: previews are cut by byte index; a multibyte character straddling
    /// the cut must not panic. Covers both thresholds (non-object at 497,
    /// object values at 97).
    #[test]
    fn truncate_payload_handles_multibyte_at_both_thresholds() {
        // Non-object: `"` + 495 ASCII puts the 2-byte 'é' across byte 497.
        let long = serde_json::Value::String(format!("{}é{}", "a".repeat(495), "b".repeat(100)));
        let out = truncate_payload(&long);
        let text = out.as_str().expect("string preview");
        assert!(text.ends_with("..."));
        assert!(text.len() <= 500);

        // Object value: `"` + 95 ASCII puts the 4-byte emoji across byte 97.
        let value = format!("{}\u{1F600}{}", "a".repeat(95), "b".repeat(500));
        let obj = serde_json::json!({ "k": value });
        let out = truncate_payload(&obj);
        let preview = out["k"].as_str().expect("truncated value");
        assert!(preview.ends_with("..."));
        assert!(preview.len() <= 100);
    }

    /// A-09: previews shown in the UI must not leak credentials, but must keep
    /// ordinary data (including look-alike keys such as `total_tokens`).
    #[test]
    fn preview_redacts_secrets_but_keeps_data() {
        let payload = serde_json::json!({
            "headers": {
                "Authorization": "Bearer abc",
                "cookie": "z8_session=xyz",
                "X-Api-Key": "k-123",
                "accept": "application/json"
            },
            "url": "https://bob:hunter2@api.example.com/v1?token=t0k&q=search",
            "usage": { "total_tokens": 42, "max_tokens": 100 },
            "items": [{ "password": "p", "name": "keep" }]
        });

        let preview = truncate_payload(&payload);
        let text = preview.to_string();
        for (i, secret) in ["abc", "xyz", "k-123", "hunter2", "t0k", "\"p\""]
            .iter()
            .enumerate()
        {
            // Don't echo the secret into test output; its index is enough.
            assert!(
                !text.contains(secret),
                "secret #{i} leaked into the preview"
            );
        }
        assert_eq!(preview["headers"]["accept"], "application/json");
        assert_eq!(preview["usage"]["total_tokens"], 42);
        assert_eq!(preview["items"][0]["name"], "keep");
        assert_eq!(
            preview["url"],
            "https://bob:***@api.example.com/v1?token=***&q=search"
        );

        // The functional payload is untouched.
        assert_eq!(payload["headers"]["Authorization"], "Bearer abc");
    }
}
