//! Durable, fenced claims for saved-workflow jobs. An expired claim is
//! interrupted, never put back on the queue: earlier side effects are unknown.

use sqlx::{PgPool, SqlitePool};
use uuid::Uuid;

use crate::StorageError;

pub const LEASE_MS: i64 = 30_000;

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct Job {
    pub id: String,
    pub flow_id: String,
    pub flow_revision: String,
    pub state: String,
    pub created_ms: i64,
}

#[derive(Debug, sqlx::FromRow)]
pub struct JobClaim {
    pub id: String,
    pub flow_id: String,
    pub owner_id: String,
    pub flow_revision: String,
    pub lease_token: String,
}

#[derive(Debug, Clone, Copy)]
pub enum JobOutcome {
    Completed,
    Failed,
    Interrupted,
}

impl JobOutcome {
    fn state(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[async_trait::async_trait]
pub trait JobQueue: Send + Sync {
    /// Insert only if the flow currently belongs to this owner.
    async fn enqueue(
        &self,
        flow: Uuid,
        owner: Uuid,
        revision: &str,
    ) -> Result<Option<Job>, StorageError>;
    async fn get_owned(&self, id: Uuid, owner: Uuid) -> Result<Option<Job>, StorageError>;
    async fn claim(&self) -> Result<Option<JobClaim>, StorageError>;
    async fn renew(&self, claim: &JobClaim) -> Result<bool, StorageError>;
    async fn finish(&self, claim: &JobClaim, outcome: JobOutcome) -> Result<bool, StorageError>;
    async fn interrupt_expired(&self) -> Result<u64, StorageError>;
}

pub struct SqliteJobQueue(pub SqlitePool);
pub struct PgJobQueue(pub PgPool);

macro_rules! clock_sql {
    (sqlite) => {
        "CAST(unixepoch('subsec') * 1000 AS BIGINT)"
    };
    (pg) => {
        "CAST(EXTRACT(EPOCH FROM clock_timestamp()) * 1000 AS BIGINT)"
    };
}

macro_rules! finish_job {
    (sqlite, $pool:expr, $claim:expr, $outcome:expr) => {{
        let changed = sqlx::query(concat!(
            "UPDATE workflow_jobs SET state = ?3, lease_token = NULL, lease_until_ms = NULL",
            " WHERE id = ?1 AND lease_token = ?2",
            " AND state = 'leased' AND lease_until_ms > ",
            clock_sql!(sqlite)
        ))
        .bind(&$claim.id)
        .bind(&$claim.lease_token)
        .bind($outcome.state())
        .execute($pool)
        .await?
        .rows_affected();
        Ok(changed == 1)
    }};
    (pg, $pool:expr, $claim:expr, $outcome:expr) => {{
        let mut tx = $pool.begin().await?;
        let changed = sqlx::query(concat!(
            "UPDATE workflow_jobs SET state = $3, lease_token = NULL, lease_until_ms = NULL",
            " WHERE id = $1 AND lease_token = $2",
            " AND state = 'leased' AND lease_until_ms > ",
            clock_sql!(pg)
        ))
        .bind(&$claim.id)
        .bind(&$claim.lease_token)
        .bind($outcome.state())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed == 1 {
            let (status, error) = match $outcome {
                JobOutcome::Completed => ("completed", None),
                JobOutcome::Failed => ("error", Some("Queued workflow failed")),
                JobOutcome::Interrupted => ("stopped", Some("Queued workflow interrupted")),
            };
            // Separate statement: if the queue UPDATE waited for a recorder
            // transaction, this snapshot must see the just-inserted history.
            sqlx::query(
                "UPDATE executions SET status = $2, completed_at = NOW(), error = $3,
                 duration_ms = GREATEST(0, (EXTRACT(EPOCH FROM NOW() - started_at) * 1000)::bigint)
                 WHERE trace_id = $1 AND status = 'running'",
            )
            .bind(&$claim.id)
            .bind(status)
            .bind(error)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(changed == 1)
    }};
}

macro_rules! expire_jobs {
    (sqlite, $pool:expr) => {
        Ok(sqlx::query(concat!(
            "UPDATE workflow_jobs SET state = 'interrupted', lease_token = NULL, lease_until_ms = NULL",
            " WHERE state = 'leased' AND lease_until_ms <= ", clock_sql!(sqlite)
        )).execute($pool).await?.rows_affected())
    };
    (pg, $pool:expr) => {{
        let mut tx = $pool.begin().await?;
        let expired: Vec<String> = sqlx::query_scalar(concat!(
            "UPDATE workflow_jobs SET state = 'interrupted', lease_token = NULL, lease_until_ms = NULL",
            " WHERE id IN (SELECT id FROM workflow_jobs",
            " WHERE state = 'leased' AND lease_until_ms <= ", clock_sql!(pg),
            " ORDER BY lease_until_ms, id LIMIT 100 FOR UPDATE SKIP LOCKED) RETURNING id"
        )).fetch_all(&mut *tx).await?;
        if !expired.is_empty() {
            sqlx::query(
                "UPDATE executions SET status = 'stopped', completed_at = NOW(),
                 duration_ms = GREATEST(0, (EXTRACT(EPOCH FROM NOW() - started_at) * 1000)::bigint),
                 error = 'Interrupted: the job lease expired'
                 WHERE trace_id = ANY($1) AND status = 'running'"
            ).bind(&expired).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(expired.len() as u64)
    }};
}

macro_rules! define_queue {
    ($queue:ident, $clock:ident, $one:literal, $two:literal, $three:literal, $four:literal, $locking:literal, $eligible:literal) => {
        #[async_trait::async_trait]
        impl JobQueue for $queue {
            async fn enqueue(&self, flow: Uuid, owner: Uuid, revision: &str) -> Result<Option<Job>, StorageError> {
                Ok(sqlx::query_as(concat!(
                    "INSERT INTO workflow_jobs (id, flow_id, owner_id, flow_revision, state, created_ms) ",
                    "SELECT ", $one, ", id, user_id, ", $four, ", 'queued', ", clock_sql!($clock),
                    " FROM flows WHERE id = ", $two, " AND user_id = ", $three,
                    " RETURNING id, flow_id, flow_revision, state, created_ms"
                ))
                .bind(Uuid::now_v7().to_string())
                .bind(flow.to_string())
                .bind(owner.to_string())
                .bind(revision)
                .fetch_optional(&self.0).await?)
            }

            async fn get_owned(&self, id: Uuid, owner: Uuid) -> Result<Option<Job>, StorageError> {
                Ok(sqlx::query_as(concat!(
                    "SELECT id, flow_id, flow_revision, state, created_ms FROM workflow_jobs",
                    " WHERE id = ", $one, " AND owner_id = ", $two
                ))
                .bind(id.to_string())
                .bind(owner.to_string())
                .fetch_optional(&self.0).await?)
            }

            async fn claim(&self) -> Result<Option<JobClaim>, StorageError> {
                // One atomic UPDATE, with row locking for PostgreSQL. The
                // database supplies time so clients cannot extend stale leases
                // by using different wall clocks.
                let result = sqlx::query_as(concat!(
                    "UPDATE workflow_jobs SET state = 'leased', lease_token = ", $one,
                    ", lease_until_ms = ", clock_sql!($clock), " + ", $two,
                    " WHERE id = (SELECT q.id FROM workflow_jobs q WHERE q.state = 'queued'",
                    $eligible, " ORDER BY q.created_ms, q.id LIMIT 1", $locking, ") AND state = 'queued'",
                    " RETURNING id, flow_id, owner_id, flow_revision, lease_token"
                ))
                .bind(Uuid::now_v7().to_string())
                .bind(LEASE_MS)
                .fetch_optional(&self.0).await;
                match result {
                    // The unique index closes the race when two transactions
                    // select different pending jobs for the same flow.
                    Err(error) if error.as_database_error().and_then(|e| e.constraint())
                        == Some("idx_workflow_jobs_one_lease_per_flow") => Ok(None),
                    other => Ok(other?),
                }
            }

            async fn renew(&self, claim: &JobClaim) -> Result<bool, StorageError> {
                let affected = sqlx::query(concat!(
                    "UPDATE workflow_jobs SET lease_until_ms = ", clock_sql!($clock), " + ", $three,
                    " WHERE id = ", $one, " AND lease_token = ", $two,
                    " AND state = 'leased' AND lease_until_ms > ", clock_sql!($clock)
                )).bind(&claim.id).bind(&claim.lease_token).bind(LEASE_MS).execute(&self.0).await?.rows_affected();
                Ok(affected == 1)
            }

            async fn finish(&self, claim: &JobClaim, outcome: JobOutcome) -> Result<bool, StorageError> {
                finish_job!($clock, &self.0, claim, outcome)
            }

            async fn interrupt_expired(&self) -> Result<u64, StorageError> {
                expire_jobs!($clock, &self.0)
            }
        }
    }
}

define_queue!(SqliteJobQueue, sqlite, "?1", "?2", "?3", "?4", "", "");
define_queue!(
    PgJobQueue,
    pg,
    "$1",
    "$2",
    "$3",
    "$4",
    " FOR UPDATE SKIP LOCKED",
    " AND NOT EXISTS (SELECT 1 FROM workflow_jobs active WHERE active.flow_id = q.flow_id AND active.state = 'leased')"
);
