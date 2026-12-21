//! Application shared state.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use z8run_core::engine::FlowEngine;
use z8run_core::nodes::http_out::{self, WebhookResponders};
use z8run_storage::credential_vault::CredentialVault;
use z8run_storage::job_queue::JobQueue;
use z8run_storage::repository::{ExecutionRepository, FlowRepository, UserRepository};

/// Global application state, shared between handlers.
pub struct AppState {
    /// Flow engine.
    pub engine: Arc<FlowEngine>,
    /// Storage backend (SQLite or PostgreSQL).
    pub storage: Arc<dyn FlowRepository>,
    /// User storage backend for authentication.
    pub user_storage: Arc<dyn UserRepository>,
    /// Execution-history storage (records flow runs).
    pub executions: Arc<dyn ExecutionRepository>,
    /// Opt-in durable manual execution queue.
    pub(crate) job_queue: Option<Arc<dyn JobQueue>>,
    pub(crate) google_connect: Option<Arc<crate::google_connect::GoogleConnect>>,
    pub(crate) draft_model: Option<Arc<dyn crate::draft_model::DraftModel>>,
    pub(crate) draft_timeout: std::time::Duration,
    pub(crate) draft_slots: tokio::sync::Semaphore,
    job_worker_started: AtomicBool,
    /// Credential vault for storing encrypted secrets.
    pub vault: Arc<dyn CredentialVault>,
    /// Secret for signing JWT tokens.
    pub jwt_secret: String,
    /// Server port.
    pub port: u16,
    /// Hook response channels keyed by trace_id.
    pub webhook_responders: WebhookResponders,
    /// Body, concurrency and time limits for public hooks (A-06).
    pub hook_limits: crate::hook_limits::HookLimits,
    /// WASM plugins registered with the engine, listed in the editor.
    plugin_nodes: std::sync::RwLock<Vec<z8run_runtime::PluginManifest>>,
}

impl AppState {
    pub fn new(
        storage: Arc<dyn FlowRepository>,
        user_storage: Arc<dyn UserRepository>,
        executions: Arc<dyn ExecutionRepository>,
        vault: Arc<dyn CredentialVault>,
        jwt_secret: String,
        port: u16,
    ) -> Self {
        let responders: WebhookResponders = Arc::new(RwLock::new(HashMap::new()));
        // Initialize the global responder map so http-out nodes can access it
        http_out::init_webhook_responders(Arc::clone(&responders));

        let engine = Arc::new(FlowEngine::new());

        // Persist execution history: a background task subscribes to engine
        // events and records each run's start/completion (FUNC-008). It covers
        // every trigger source (API and hooks) since all execution flows
        // through the same event stream.
        crate::execution_recorder::spawn(
            engine.subscribe_events(),
            Arc::clone(&executions),
            crate::error_workflow::Dispatcher::new(
                Arc::downgrade(&engine),
                Arc::clone(&storage),
                Arc::clone(&vault),
            ),
        );

        let google_connect = crate::google_connect::GoogleConnect::from_env()
            .unwrap_or_else(|reason| {
                tracing::warn!(reason, "Google Connect remains disabled");
                None
            })
            .map(|connect| {
                let connect = Arc::new(connect);
                connect.spawn_maintenance(Arc::clone(&storage));
                connect
            });
        Self {
            engine,
            storage,
            user_storage,
            executions,
            job_queue: None,
            google_connect,
            draft_model: None,
            draft_timeout: std::time::Duration::from_secs(20),
            draft_slots: tokio::sync::Semaphore::new(
                crate::draft_model::DraftConcurrency::default().limit(),
            ),
            job_worker_started: AtomicBool::new(false),
            vault,
            jwt_secret,
            port,
            webhook_responders: responders,
            hook_limits: crate::hook_limits::HookLimits::from_env(),
            plugin_nodes: std::sync::RwLock::new(Vec::new()),
        }
    }

    /// Configure the opt-in queue before starting the server.
    pub fn with_job_queue(mut self, queue: Arc<dyn JobQueue>) -> Self {
        self.job_queue = Some(queue);
        self
    }

    /// Inject a draft model in local tests; an owner profile is still required.
    pub fn with_draft_model(mut self, model: Arc<dyn crate::draft_model::DraftModel>) -> Self {
        self.draft_model = Some(model);
        self
    }

    /// Set the validated HTTP deadline before exposing the API.
    pub fn with_draft_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.draft_timeout = timeout;
        self
    }

    /// Set the validated per-process admission limit before exposing the API.
    pub fn with_draft_concurrency(mut self, limit: crate::draft_model::DraftConcurrency) -> Self {
        self.draft_slots = tokio::sync::Semaphore::new(limit.limit());
        self
    }

    /// Start one consumer after all builtin and plugin nodes are registered.
    pub fn start_job_worker(self: &Arc<Self>) {
        if self.job_queue.is_some() && !self.job_worker_started.swap(true, Ordering::SeqCst) {
            crate::job_worker::spawn(Arc::downgrade(self));
        }
    }

    /// Records the plugins registered with the engine at startup.
    pub fn set_plugin_nodes(&self, plugins: Vec<z8run_runtime::PluginManifest>) {
        *self.plugin_nodes.write().unwrap_or_else(|e| e.into_inner()) = plugins;
    }

    /// Plugins registered with the engine.
    pub fn plugin_nodes(&self) -> Vec<z8run_runtime::PluginManifest> {
        self.plugin_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}
