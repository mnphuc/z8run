//! Flow repository: CRUD operations on the database.

use uuid::Uuid;
use z8run_core::flow::Flow;

use crate::StorageError;

/// Repository trait for flows.
/// Implemented for both SQLite and PostgreSQL.
#[async_trait::async_trait]
pub trait FlowRepository: Send + Sync {
    /// Open the dedicated Google Connect grant store, never the generic Vault.
    async fn open_google_grants(
        &self,
        _key: &[u8; 32],
    ) -> Result<crate::google_grants::GoogleGrantStore, StorageError> {
        Err(StorageError::Database(
            "Google Connect persistence is unavailable on this backend".into(),
        ))
    }

    /// Saves a flow (creates or updates).
    async fn save_flow(&self, flow: &Flow) -> Result<(), StorageError>;

    /// Replace the saved canvas only while owner and serialized revision still match.
    async fn save_reviewed_canvas(
        &self,
        flow: &Flow,
        owner: Uuid,
        expected: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, StorageError>;

    /// Gets a flow by ID.
    async fn get_flow(&self, id: Uuid) -> Result<Flow, StorageError>;

    /// Lists all flows.
    async fn list_flows(&self) -> Result<Vec<Flow>, StorageError>;

    /// Deletes a flow by ID.
    async fn delete_flow(&self, id: Uuid) -> Result<(), StorageError>;

    /// Searches flows by name (partial match).
    async fn search_flows(&self, query: &str) -> Result<Vec<Flow>, StorageError>;

    /// Saves a flow with an owner user_id.
    async fn save_flow_with_user(&self, flow: &Flow, user_id: Uuid) -> Result<(), StorageError>;

    /// Lists flows belonging to a specific user.
    async fn list_flows_by_user(&self, user_id: Uuid) -> Result<Vec<Flow>, StorageError>;

    /// Gets a flow only if it belongs to the given user.
    async fn get_flow_for_user(&self, id: Uuid, user_id: Uuid) -> Result<Flow, StorageError>;

    /// Deletes a flow only if it belongs to the given user.
    async fn delete_flow_for_user(&self, id: Uuid, user_id: Uuid) -> Result<(), StorageError>;

    /// Returns the owner `user_id` of a flow.
    ///
    /// `Ok(None)` means the flow exists but has no recorded owner (legacy
    /// rows); `Err(FlowNotFound)` means it does not exist. Used by the public
    /// hook path to scope credential resolution to the flow's owner.
    async fn get_flow_owner(&self, id: Uuid) -> Result<Option<Uuid>, StorageError>;

    /// Deploys a flow: atomically replaces its immutable snapshot and its hook
    /// routes.
    ///
    /// Hooks execute `snapshot`, never the live (editable) flow, so editing the
    /// canvas cannot change what a published URL runs until the next deploy.
    async fn deploy_flow(
        &self,
        flow_id: Uuid,
        user_id: Uuid,
        snapshot: &Flow,
        routes: &[HookRoute],
    ) -> Result<(), StorageError>;

    /// Finds a deployed hook route matching `flow_id` + `method` + `path`.
    ///
    /// Returns the owner and the trigger node bound to the route, or `None`
    /// when the flow is not deployed for that method/path.
    async fn find_hook_route(
        &self,
        flow_id: Uuid,
        method: &str,
        path: &str,
    ) -> Result<Option<HookMatch>, StorageError>;

    /// Returns the deployed snapshot of a flow, if it is deployed.
    async fn get_deployment(&self, flow_id: Uuid) -> Result<Option<Flow>, StorageError>;

    /// Removes a flow's deployment snapshot and all of its hook routes.
    async fn undeploy_flow(&self, flow_id: Uuid) -> Result<(), StorageError>;
}

/// A matched hook route: who owns it and which trigger node it is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookMatch {
    /// Owner of the deployed flow (scopes vault access).
    pub user_id: Uuid,
    /// Canvas id of the trigger node that declared the route.
    pub node_id: String,
}

/// A single HTTP entry point a deployed flow exposes under `/hook/{flow_id}`.
#[derive(Debug, Clone)]
pub struct HookRoute {
    /// Uppercase HTTP method (e.g. `POST`).
    pub method: String,
    /// Normalized sub-path (e.g. `/` or `/branch`).
    pub path: String,
    /// Canvas id of the trigger node that declared this route.
    pub node_id: String,
    /// Canvas node type that declared this route (e.g. `http-in`).
    pub node_type: String,
}

/// User record.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UserRecord {
    pub id: Uuid,
    pub email: String,
    pub username: String,
    pub password_hash: String,
    pub roles: Vec<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Connection record (decrypted).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConnectionRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub conn_type: String,
    pub data: serde_json::Value,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Record of a flow execution.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExecutionRecord {
    pub id: Uuid,
    pub flow_id: Uuid,
    pub trace_id: Uuid,
    pub status: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub completed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
    pub node_logs: serde_json::Value,
    /// True only for a run started without an external trigger payload.
    #[serde(default)]
    pub no_trigger_payload: bool,
}

/// Repository trait for execution history.
#[async_trait::async_trait]
pub trait ExecutionRepository: Send + Sync {
    /// Records the start of an execution.
    async fn record_start(
        &self,
        flow_id: Uuid,
        trace_id: Uuid,
        no_trigger_payload: bool,
    ) -> Result<Uuid, StorageError>;

    /// Store the immutable, opt-in manual graph bound to its owner and trace.
    async fn remember_retry_revision(
        &self,
        flow: Uuid,
        owner: Uuid,
        trace: Uuid,
        revision: &crate::retry_revision::RetryRevision,
    ) -> Result<bool, StorageError>;

    /// Look up a retained snapshot without returning it through history.
    async fn load_retry_revision(
        &self,
        flow: Uuid,
        owner: Uuid,
        trace: Uuid,
    ) -> Result<Option<crate::retry_revision::RetryRevision>, StorageError>;

    /// List a flow owner's retained trace IDs and revision timestamps, without loading graphs.
    async fn retry_revision_summaries(
        &self,
        flow: Uuid,
        owner: Uuid,
    ) -> Result<Vec<crate::retry_revision::RetryRevisionSummary>, StorageError>;

    /// Discard a staged snapshot when the engine rejects the start.
    async fn forget_retry_revision(
        &self,
        flow: Uuid,
        owner: Uuid,
        trace: Uuid,
    ) -> Result<(), StorageError>;

    /// Records the end of an execution (`completed`, `error` or `stopped`).
    /// Only a `running` execution is updated, so a late or duplicate event
    /// can't overwrite a terminal state.
    async fn record_completion(
        &self,
        execution_id: Uuid,
        status: &str,
        duration_ms: u64,
        error: Option<&str>,
    ) -> Result<(), StorageError>;

    /// Marks executions still `running` that started before `started_before`
    /// as `stopped` with `reason`, returning how many were updated. Called at
    /// startup: those runs belonged to a previous process (crash, restart,
    /// or a dropped terminal event). Assumes one z8run process per database,
    /// which the in-memory engine and hook state already require.
    async fn interrupt_running(
        &self,
        started_before: chrono::DateTime<chrono::Utc>,
        reason: &str,
    ) -> Result<u64, StorageError>;

    /// Gets the execution history of a flow.
    async fn get_history(
        &self,
        flow_id: Uuid,
        limit: usize,
    ) -> Result<Vec<ExecutionRecord>, StorageError>;
}

/// Repository trait for users.
#[async_trait::async_trait]
pub trait UserRepository: Send + Sync {
    /// Creates a new user.
    async fn create_user(&self, user: &UserRecord) -> Result<(), StorageError>;

    /// Gets a user by ID.
    async fn get_user_by_id(&self, id: Uuid) -> Result<UserRecord, StorageError>;

    /// Gets a user by email.
    async fn get_user_by_email(&self, email: &str) -> Result<UserRecord, StorageError>;

    /// Gets a user by username.
    async fn get_user_by_username(&self, username: &str) -> Result<UserRecord, StorageError>;
}
