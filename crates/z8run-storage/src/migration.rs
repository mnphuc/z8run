//! Automatic schema migration system.
//! Supports both SQLite and PostgreSQL.

use crate::StorageError;

/// Migration SQL for PostgreSQL.
pub const PG_MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS flows (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    version TEXT NOT NULL DEFAULT '0.1.0',
    data JSONB NOT NULL,
    status TEXT NOT NULL DEFAULT 'idle',
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flows_name ON flows(name);
CREATE INDEX IF NOT EXISTS idx_flows_status ON flows(status);

CREATE TABLE IF NOT EXISTS executions (
    id TEXT PRIMARY KEY,
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    trace_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running',
    started_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    duration_ms BIGINT,
    error TEXT,
    node_logs JSONB NOT NULL DEFAULT '{}'
);

CREATE INDEX IF NOT EXISTS idx_executions_flow_id ON executions(flow_id);
CREATE INDEX IF NOT EXISTS idx_executions_trace_id ON executions(trace_id);

CREATE TABLE IF NOT EXISTS credentials (
    key TEXT PRIMARY KEY,
    encrypted_value BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TIMESTAMPTZ NOT NULL
);
"#;

/// Migration SQL for PostgreSQL V2 (users and connections).
pub const PG_MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    roles TEXT NOT NULL DEFAULT 'user',
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
CREATE INDEX IF NOT EXISTS idx_users_username ON users(username);

CREATE TABLE IF NOT EXISTS connections (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    conn_type TEXT NOT NULL,
    encrypted_data BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_connections_user_id ON connections(user_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_connections_user_name ON connections(user_id, name);

ALTER TABLE flows ADD COLUMN IF NOT EXISTS user_id TEXT REFERENCES users(id);
CREATE INDEX IF NOT EXISTS idx_flows_user_id ON flows(user_id);
"#;

/// Migration SQL for PostgreSQL V3 (per-user credential vault).
///
/// The old `credentials` table keyed secrets by `key` alone, so any
/// authenticated user could read or overwrite another user's credentials.
/// This migration rebuilds the table scoped to `(user_id, key)`. Existing
/// rows had no owner and were globally accessible, so they are dropped: they
/// must be re-added by their rightful owner after upgrade.
pub const PG_MIGRATION_V3: &str = r#"
DROP TABLE IF EXISTS credentials;

CREATE TABLE credentials (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    encrypted_value BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (user_id, key)
);
"#;

/// Migration SQL for PostgreSQL V4 (persisted hook routes).
///
/// Records the exact `(method, path)` each deployed flow exposes under
/// `/hook/{flow_id}`, together with its owner. The public hook handler matches
/// against this table so an attacker cannot trigger an arbitrary flow by
/// guessing its id, use the wrong method/path, or hit an undeployed flow.
pub const PG_MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS hook_routes (
    flow_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    node_type TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (flow_id, method, path)
);

CREATE INDEX IF NOT EXISTS idx_hook_routes_flow ON hook_routes(flow_id);
"#;

/// Migration SQL for PostgreSQL V5 (deployment snapshots, A-01/A-05).
///
/// Hook routes now record the canvas `node_id` of the trigger that declared
/// them, so a request is authorized and executed against that exact node. The
/// deployed flow is kept as an immutable snapshot in `flow_deployments`, so
/// editing the canvas never changes what a live hook runs until redeploy.
/// Existing routes carry no node id and are dropped: deployed flows must be
/// redeployed (fail closed).
pub const PG_MIGRATION_V5: &str = r#"
DROP TABLE IF EXISTS hook_routes;

CREATE TABLE hook_routes (
    flow_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    node_id TEXT NOT NULL,
    node_type TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (flow_id, method, path)
);

CREATE INDEX IF NOT EXISTS idx_hook_routes_flow ON hook_routes(flow_id);

CREATE TABLE IF NOT EXISTS flow_deployments (
    flow_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    snapshot JSONB NOT NULL,
    deployed_at TIMESTAMPTZ NOT NULL
);
"#;

/// Migration SQL for SQLite.
pub const SQLITE_MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS flows (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    version TEXT NOT NULL DEFAULT '0.1.0',
    data JSON NOT NULL,
    status TEXT NOT NULL DEFAULT 'idle',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flows_name ON flows(name);
CREATE INDEX IF NOT EXISTS idx_flows_status ON flows(status);

CREATE TABLE IF NOT EXISTS executions (
    id TEXT PRIMARY KEY,
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    trace_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'running',
    started_at TEXT NOT NULL,
    completed_at TEXT,
    duration_ms INTEGER,
    error TEXT,
    node_logs JSON NOT NULL DEFAULT '{}'
);

CREATE INDEX IF NOT EXISTS idx_executions_flow_id ON executions(flow_id);
CREATE INDEX IF NOT EXISTS idx_executions_trace_id ON executions(trace_id);

CREATE TABLE IF NOT EXISTS credentials (
    key TEXT PRIMARY KEY,
    encrypted_value BLOB NOT NULL,
    nonce BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);
"#;

/// Migration SQL for SQLite V2 (users and connections).
pub const SQLITE_MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    roles TEXT NOT NULL DEFAULT 'user',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_users_email ON users(email);
CREATE INDEX IF NOT EXISTS idx_users_username ON users(username);

CREATE TABLE IF NOT EXISTS connections (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    conn_type TEXT NOT NULL,
    encrypted_data BLOB NOT NULL,
    nonce BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_connections_user_id ON connections(user_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_connections_user_name ON connections(user_id, name);

ALTER TABLE flows ADD COLUMN user_id TEXT REFERENCES users(id);
CREATE INDEX IF NOT EXISTS idx_flows_user_id ON flows(user_id);
"#;

/// Migration SQL for SQLite V3 (per-user credential vault).
///
/// See `PG_MIGRATION_V3`. The `credentials` table is rebuilt with a composite
/// `(user_id, key)` primary key so secrets are isolated per user. Pre-existing
/// rows had no owner and are dropped.
pub const SQLITE_MIGRATION_V3: &str = r#"
DROP TABLE IF EXISTS credentials;

CREATE TABLE credentials (
    user_id TEXT NOT NULL,
    key TEXT NOT NULL,
    encrypted_value BLOB NOT NULL,
    nonce BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, key)
);
"#;

/// Migration SQL for SQLite V4 (persisted hook routes). See `PG_MIGRATION_V4`.
pub const SQLITE_MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS hook_routes (
    flow_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    node_type TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (flow_id, method, path)
);

CREATE INDEX IF NOT EXISTS idx_hook_routes_flow ON hook_routes(flow_id);
"#;

/// Migration SQL for SQLite V5 (deployment snapshots). See `PG_MIGRATION_V5`.
pub const SQLITE_MIGRATION_V5: &str = r#"
DROP TABLE IF EXISTS hook_routes;

CREATE TABLE hook_routes (
    flow_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    node_id TEXT NOT NULL,
    node_type TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (flow_id, method, path)
);

CREATE INDEX IF NOT EXISTS idx_hook_routes_flow ON hook_routes(flow_id);

CREATE TABLE IF NOT EXISTS flow_deployments (
    flow_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    snapshot TEXT NOT NULL,
    deployed_at TEXT NOT NULL
);
"#;

/// Helper: split SQL into individual statements, strip comments.
fn split_statements(sql: &str) -> Vec<String> {
    sql.split(';')
        .map(|chunk| {
            chunk
                .lines()
                .filter(|line| !line.trim().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

// Same schema in both backends. Keep jobs separate from execution history:
// an enqueued or interrupted request may never have started the engine.
const JOB_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_jobs (
    id TEXT PRIMARY KEY,
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    flow_revision TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'leased', 'completed', 'failed', 'interrupted')),
    created_ms BIGINT NOT NULL,
    lease_token TEXT,
    lease_until_ms BIGINT,
    CHECK (
        (state = 'leased' AND lease_token IS NOT NULL AND lease_until_ms IS NOT NULL)
        OR (state <> 'leased' AND lease_token IS NULL AND lease_until_ms IS NULL)
    )
);
CREATE INDEX IF NOT EXISTS idx_workflow_jobs_queue ON workflow_jobs(state, created_ms, id);
CREATE INDEX IF NOT EXISTS idx_workflow_jobs_expiry ON workflow_jobs(state, lease_until_ms);
CREATE INDEX IF NOT EXISTS idx_workflow_jobs_flow_id ON workflow_jobs(flow_id);
"#;

// Opt-in projections of static manual graphs, not execution payloads.
const RETRY_REVISION_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS retry_revisions (
    trace_id TEXT PRIMARY KEY,
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    revision TEXT NOT NULL,
    graph TEXT NOT NULL CHECK (length(graph) <= 65536)
);
CREATE INDEX IF NOT EXISTS idx_retry_revision_flow ON retry_revisions(flow_id, owner_id, trace_id);
"#;

// Draft model credentials are not general-purpose vault credentials; neither
// the Vault API nor workflow references can read or change this table.
const PG_DRAFT_PROFILE_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS draft_model_profiles (
    user_id TEXT NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    encrypted_api_key BYTEA NOT NULL,
    nonce BYTEA NOT NULL
)
"#;

const SQLITE_DRAFT_PROFILE_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS draft_model_profiles (
    user_id TEXT NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    encrypted_api_key BLOB NOT NULL,
    nonce BLOB NOT NULL
)
"#;

/// Run migrations on a PostgreSQL pool.
pub async fn run_pg_migrations(pool: &sqlx::PgPool) -> Result<(), StorageError> {
    tracing::info!("Checking PostgreSQL migrations...");

    // Multiple worker processes may start against a fresh or upgraded
    // database at once. Serialize schema checks and DDL until commit.
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(908382416104016711::bigint)")
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TIMESTAMPTZ NOT NULL
        )",
    )
    .execute(&mut *tx)
    .await?;

    let applied_v1: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 1")
            .fetch_optional(&mut *tx)
            .await?;

    if applied_v1.is_none() {
        tracing::info!("Applying PostgreSQL migration V1...");

        for stmt in &split_statements(PG_MIGRATION_V1) {
            sqlx::query(stmt)
                .execute(&mut *tx)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (1, NOW())")
            .execute(&mut *tx)
            .await?;

        tracing::info!("PostgreSQL migration V1 applied successfully");
    } else {
        tracing::debug!("PostgreSQL migration V1 already applied");
    }

    let applied_v2: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 2")
            .fetch_optional(&mut *tx)
            .await?;

    if applied_v2.is_none() {
        tracing::info!("Applying PostgreSQL migration V2...");

        for stmt in &split_statements(PG_MIGRATION_V2) {
            sqlx::query(stmt)
                .execute(&mut *tx)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (2, NOW())")
            .execute(&mut *tx)
            .await?;

        tracing::info!("PostgreSQL migration V2 applied successfully");
    } else {
        tracing::debug!("PostgreSQL migration V2 already applied");
    }

    let applied_v3: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 3")
            .fetch_optional(&mut *tx)
            .await?;

    if applied_v3.is_none() {
        tracing::info!("Applying PostgreSQL migration V3...");

        for stmt in &split_statements(PG_MIGRATION_V3) {
            sqlx::query(stmt)
                .execute(&mut *tx)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (3, NOW())")
            .execute(&mut *tx)
            .await?;

        tracing::info!("PostgreSQL migration V3 applied successfully");
    } else {
        tracing::debug!("PostgreSQL migration V3 already applied");
    }

    let applied_v4: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 4")
            .fetch_optional(&mut *tx)
            .await?;

    if applied_v4.is_none() {
        tracing::info!("Applying PostgreSQL migration V4...");

        for stmt in &split_statements(PG_MIGRATION_V4) {
            sqlx::query(stmt)
                .execute(&mut *tx)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (4, NOW())")
            .execute(&mut *tx)
            .await?;

        tracing::info!("PostgreSQL migration V4 applied successfully");
    } else {
        tracing::debug!("PostgreSQL migration V4 already applied");
    }

    let applied_v5: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 5")
            .fetch_optional(&mut *tx)
            .await?;

    if applied_v5.is_none() {
        tracing::info!("Applying PostgreSQL migration V5...");

        for stmt in &split_statements(PG_MIGRATION_V5) {
            sqlx::query(stmt)
                .execute(&mut *tx)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (5, NOW())")
            .execute(&mut *tx)
            .await?;

        tracing::info!("PostgreSQL migration V5 applied successfully");
    } else {
        tracing::debug!("PostgreSQL migration V5 already applied");
    }

    let applied_v6: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 6")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v6.is_none() {
        sqlx::query(
            "ALTER TABLE executions ADD COLUMN no_trigger_payload BOOLEAN NOT NULL DEFAULT FALSE",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (6, NOW())")
            .execute(&mut *tx)
            .await?;
    }

    let applied_v7: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 7")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v7.is_none() {
        for statement in split_statements(JOB_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (7, NOW())")
            .execute(&mut *tx)
            .await?;
    }

    let applied_v8: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 8")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v8.is_none() {
        sqlx::query(
            "CREATE UNIQUE INDEX idx_workflow_jobs_one_lease_per_flow ON workflow_jobs(flow_id) WHERE state = 'leased'",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (8, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v9: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 9")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v9.is_none() {
        for statement in split_statements(RETRY_REVISION_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (9, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v10: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 10")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v10.is_none() {
        for statement in split_statements(crate::interval_schedules::PG_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (10, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v11: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 11")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v11.is_none() {
        for statement in split_statements(crate::interval_schedules::PG_JOBS_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (11, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    // Check versions individually: V11 may ship separately from V12.
    let applied_v12: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 12")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v12.is_none() {
        for statement in split_statements(crate::google_grants::PG_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (12, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v13: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 13")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v13.is_none() {
        for statement in split_statements(crate::google_grants::refresh::PG_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (13, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v14: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 14")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v14.is_none() {
        for statement in split_statements(crate::interval_schedules::PG_SUBFLOW_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (14, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    let applied_v15: Option<(i32,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 15")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v15.is_none() {
        sqlx::query(PG_DRAFT_PROFILE_MIGRATION)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (15, NOW())")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    Ok(())
}

/// Run migrations on a SQLite pool.
pub async fn run_sqlite_migrations(pool: &sqlx::SqlitePool) -> Result<(), StorageError> {
    tracing::info!("Checking SQLite migrations...");

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL
        )",
    )
    .execute(pool)
    .await?;

    let applied_v1: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 1")
            .fetch_optional(pool)
            .await?;

    if applied_v1.is_none() {
        tracing::info!("Applying SQLite migration V1...");

        for stmt in &split_statements(SQLITE_MIGRATION_V1) {
            sqlx::query(stmt)
                .execute(pool)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (1, ?1)")
            .bind(&now)
            .execute(pool)
            .await?;

        tracing::info!("SQLite migration V1 applied successfully");
    } else {
        tracing::debug!("SQLite migration V1 already applied");
    }

    let applied_v2: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 2")
            .fetch_optional(pool)
            .await?;

    if applied_v2.is_none() {
        tracing::info!("Applying SQLite migration V2...");

        for stmt in &split_statements(SQLITE_MIGRATION_V2) {
            match sqlx::query(stmt).execute(pool).await {
                Ok(_) => {}
                Err(e) => {
                    // For SQLite, some statements like ALTER TABLE ADD COLUMN may fail
                    // if the column already exists. Log and continue.
                    tracing::debug!("Migration statement possibly already applied: {}", e);
                }
            }
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (2, ?1)")
            .bind(&now)
            .execute(pool)
            .await?;

        tracing::info!("SQLite migration V2 applied successfully");
    } else {
        tracing::debug!("SQLite migration V2 already applied");
    }

    let applied_v3: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 3")
            .fetch_optional(pool)
            .await?;

    if applied_v3.is_none() {
        tracing::info!("Applying SQLite migration V3...");

        for stmt in &split_statements(SQLITE_MIGRATION_V3) {
            sqlx::query(stmt)
                .execute(pool)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (3, ?1)")
            .bind(&now)
            .execute(pool)
            .await?;

        tracing::info!("SQLite migration V3 applied successfully");
    } else {
        tracing::debug!("SQLite migration V3 already applied");
    }

    let applied_v4: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 4")
            .fetch_optional(pool)
            .await?;

    if applied_v4.is_none() {
        tracing::info!("Applying SQLite migration V4...");

        for stmt in &split_statements(SQLITE_MIGRATION_V4) {
            sqlx::query(stmt)
                .execute(pool)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (4, ?1)")
            .bind(&now)
            .execute(pool)
            .await?;

        tracing::info!("SQLite migration V4 applied successfully");
    } else {
        tracing::debug!("SQLite migration V4 already applied");
    }

    let applied_v5: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 5")
            .fetch_optional(pool)
            .await?;

    if applied_v5.is_none() {
        tracing::info!("Applying SQLite migration V5...");

        for stmt in &split_statements(SQLITE_MIGRATION_V5) {
            sqlx::query(stmt)
                .execute(pool)
                .await
                .map_err(|e| StorageError::Migration(format!("Failed to execute: {}", e)))?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (5, ?1)")
            .bind(&now)
            .execute(pool)
            .await?;

        tracing::info!("SQLite migration V5 applied successfully");
    } else {
        tracing::debug!("SQLite migration V5 already applied");
    }

    let mut tx = pool.begin().await?;
    let applied_v6: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 6")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v6.is_none() {
        sqlx::query(
            "ALTER TABLE executions ADD COLUMN no_trigger_payload BOOLEAN NOT NULL DEFAULT 0",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (6, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    let mut tx = pool.begin().await?;
    let applied_v7: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 7")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v7.is_none() {
        for statement in split_statements(JOB_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (7, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    // Version 8 is PostgreSQL-only (shared worker claim serialization).
    let mut tx = pool.begin().await?;
    let applied_v9: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 9")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v9.is_none() {
        for statement in split_statements(RETRY_REVISION_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (9, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    // Take the writer lock before testing V12 so concurrent startup is safe.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let applied_v12: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 12")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v12.is_none() {
        for statement in split_statements(crate::google_grants::SQLITE_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (12, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    let applied_v13: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 13")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v13.is_none() {
        for statement in split_statements(crate::google_grants::refresh::SQLITE_MIGRATION) {
            sqlx::query(&statement).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (13, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    let applied_v15: Option<(i64,)> =
        sqlx::query_as("SELECT version FROM schema_migrations WHERE version = 15")
            .fetch_optional(&mut *tx)
            .await?;
    if applied_v15.is_none() {
        sqlx::query(SQLITE_DRAFT_PROFILE_MIGRATION)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO schema_migrations (version, applied_at) VALUES (15, ?1)")
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    Ok(())
}
