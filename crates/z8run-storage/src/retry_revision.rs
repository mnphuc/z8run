//! Owner-bound, bounded retention for snapshots of opted-in manual runs.

use crate::StorageError;
use sqlx::{PgPool, SqlitePool};
use uuid::Uuid;

/// Internal snapshot record. Not serialized into public execution history.
#[derive(sqlx::FromRow)]
pub struct RetryRevision {
    pub revision: String,
    pub graph: String,
}

/// Minimal metadata for the owning user's run history.
#[derive(sqlx::FromRow)]
pub struct RetryRevisionSummary {
    pub trace_id: String,
    pub revision: String,
}

pub const MAX_GRAPH_BYTES: usize = 64 * 1024;

macro_rules! backend {
    ($remember:ident, $load:ident, $forget:ident, $list:ident, $pool:ty,
     $one:literal, $two:literal, $three:literal, $four:literal, $five:literal, $lock:literal) => {
        pub(crate) async fn $remember(
            pool: &$pool,
            flow: Uuid,
            owner: Uuid,
            trace: Uuid,
            revision: &RetryRevision,
        ) -> Result<bool, StorageError> {
            if revision.graph.len() > MAX_GRAPH_BYTES {
                return Err(StorageError::Serialization("Retry revision is too large".into()));
            }
            let mut tx = pool.begin().await?;
            if !$lock.is_empty() {
                // Serialize PostgreSQL retention updates for this flow. SQLite
                // transactions acquire their writer lock on the first INSERT.
                let owned: Option<String> = sqlx::query_scalar(concat!(
                    "SELECT id FROM flows WHERE id = ", $one, " AND user_id = ", $two, $lock
                ))
                .bind(flow.to_string())
                .bind(owner.to_string())
                .fetch_optional(&mut *tx)
                .await?;
                if owned.is_none() {
                    return Ok(false);
                }
            }
            let changed = sqlx::query(concat!(
                "INSERT INTO retry_revisions (flow_id, owner_id, trace_id, revision, graph)"
                , " SELECT id, user_id, ", $three, ", ", $four, ", ", $five,
                " FROM flows WHERE id = ", $one, " AND user_id = ", $two
            ))
            .bind(flow.to_string())
            .bind(owner.to_string())
            .bind(trace.to_string())
            .bind(&revision.revision)
            .bind(&revision.graph)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if changed != 1 {
                return Ok(false);
            }
            // Keep the new snapshot and at most nine earlier snapshots, even
            // if wall time moved backwards when creating the trace UUID.
            sqlx::query(concat!(
                "DELETE FROM retry_revisions WHERE flow_id = ", $one, " AND owner_id = ", $two,
                " AND trace_id <> ", $three, " AND trace_id NOT IN (SELECT trace_id FROM retry_revisions",
                " WHERE flow_id = ", $one, " AND owner_id = ", $two,
                " AND trace_id <> ", $three, " ORDER BY trace_id DESC LIMIT 9)"
            ))
            .bind(flow.to_string())
            .bind(owner.to_string())
            .bind(trace.to_string())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        }

        pub(crate) async fn $load(
            pool: &$pool,
            flow: Uuid,
            owner: Uuid,
            trace: Uuid,
        ) -> Result<Option<RetryRevision>, StorageError> {
            Ok(sqlx::query_as(concat!(
                "SELECT r.revision, r.graph FROM retry_revisions r JOIN flows f ON f.id = r.flow_id",
                " WHERE r.flow_id = ", $one, " AND r.owner_id = ", $two,
                " AND f.user_id = ", $two, " AND r.trace_id = ", $three
            ))
            .bind(flow.to_string())
            .bind(owner.to_string())
            .bind(trace.to_string())
            .fetch_optional(pool)
            .await?)
        }

        pub(crate) async fn $list(
            pool: &$pool,
            flow: Uuid,
            owner: Uuid,
        ) -> Result<Vec<RetryRevisionSummary>, StorageError> {
            Ok(sqlx::query_as(concat!(
                "SELECT r.trace_id, r.revision FROM retry_revisions r JOIN flows f ON f.id = r.flow_id",
                " WHERE r.flow_id = ", $one, " AND r.owner_id = ", $two,
                " AND f.user_id = ", $two, " ORDER BY r.trace_id DESC LIMIT 10"
            ))
            .bind(flow.to_string())
            .bind(owner.to_string())
            .fetch_all(pool)
            .await?)
        }

        pub(crate) async fn $forget(
            pool: &$pool,
            flow: Uuid,
            owner: Uuid,
            trace: Uuid,
        ) -> Result<(), StorageError> {
            sqlx::query(concat!(
                "DELETE FROM retry_revisions WHERE flow_id = ", $one,
                " AND owner_id = ", $two, " AND trace_id = ", $three
            ))
            .bind(flow.to_string())
            .bind(owner.to_string())
            .bind(trace.to_string())
            .execute(pool)
            .await?;
            Ok(())
        }
    };
}

backend!(
    remember_sqlite,
    load_sqlite,
    forget_sqlite,
    list_sqlite,
    SqlitePool,
    "?1",
    "?2",
    "?3",
    "?4",
    "?5",
    ""
);
backend!(
    remember_pg,
    load_pg,
    forget_pg,
    list_pg,
    PgPool,
    "$1",
    "$2",
    "$3",
    "$4",
    "$5",
    " FOR UPDATE"
);
