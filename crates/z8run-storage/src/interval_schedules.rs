//! Durable planning of recurring intervals. No job dispatcher or Start integration.
//!
//! A trusted caller must explicitly opt in to invoke `tick_once`. Every new
//! schedule is disabled. These rows are receipts, not executable work items.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

pub const MIN_INTERVAL_SECONDS: i32 = 60;
pub const MAX_INTERVAL_SECONDS: i32 = 86_400;

pub(crate) const PG_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_interval_schedules (
    id TEXT PRIMARY KEY,
    flow_id TEXT NOT NULL REFERENCES flows(id) ON DELETE CASCADE,
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    flow_revision TEXT NOT NULL,
    flow_updated_at TIMESTAMPTZ NOT NULL,
    interval_seconds INTEGER NOT NULL CHECK (interval_seconds BETWEEN 60 AND 86400),
    generation BIGINT NOT NULL DEFAULT 1 CHECK (generation > 0),
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    next_due_at TIMESTAMPTZ,
    UNIQUE (flow_id, owner_id),
    CHECK (enabled = (next_due_at IS NOT NULL))
);

CREATE INDEX IF NOT EXISTS idx_workflow_interval_due
    ON workflow_interval_schedules(next_due_at, id) WHERE enabled;

CREATE TABLE IF NOT EXISTS workflow_interval_occurrences (
    schedule_id TEXT NOT NULL REFERENCES workflow_interval_schedules(id) ON DELETE CASCADE,
    generation BIGINT NOT NULL,
    due_at TIMESTAMPTZ NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    flow_revision TEXT NOT NULL,
    PRIMARY KEY (schedule_id, generation, due_at)
);
"#;

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("interval must be between 60 and 86400 seconds")]
    InvalidInterval,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct IntervalSchedule {
    pub id: String,
    pub flow_id: String,
    pub flow_revision: String,
    pub interval_seconds: i32,
    pub generation: i64,
    pub enabled: bool,
    pub next_due_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct IntervalOccurrence {
    pub schedule_id: String,
    pub generation: i64,
    pub due_at: DateTime<Utc>,
    pub recorded_at: DateTime<Utc>,
    pub flow_revision: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Tick {
    Idle,
    Invalidated,
    AlreadyRecorded,
    Recorded(IntervalOccurrence),
}

#[derive(Clone)]
pub struct PgIntervalSchedules {
    pool: PgPool,
}

#[derive(sqlx::FromRow)]
struct LockedSchedule {
    id: String,
    owner_id: String,
    flow_revision: String,
    flow_updated_at: DateTime<Utc>,
    generation: i64,
    enabled: bool,
    next_due_at: Option<DateTime<Utc>>,
    current_owner: Option<String>,
    current_revision: Option<String>,
    current_updated_at: DateTime<Utc>,
}

impl LockedSchedule {
    fn current(&self) -> bool {
        self.current_owner.as_deref() == Some(self.owner_id.as_str())
            && self.current_revision.as_deref() == Some(self.flow_revision.as_str())
            && self.current_updated_at == self.flow_updated_at
    }
}

const SELECT_LOCKABLE: &str = "SELECT s.id, s.owner_id, s.flow_revision, s.flow_updated_at,
    s.generation, s.enabled, s.next_due_at, f.user_id AS current_owner,
    f.data->>'updated_at' AS current_revision, f.updated_at AS current_updated_at
    FROM workflow_interval_schedules s JOIN flows f ON f.id = s.flow_id";

impl PgIntervalSchedules {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Validate ownership and the exact editable revision before creating a
    /// disabled schedule. Do not read, store, or resolve vault credentials.
    /// Only a single standalone literal function is eligible in this slice.
    pub async fn create_disabled(
        &self,
        owner: Uuid,
        flow: Uuid,
        expected_revision: DateTime<Utc>,
        interval_seconds: i32,
    ) -> Result<Option<IntervalSchedule>, ScheduleError> {
        if !(MIN_INTERVAL_SECONDS..=MAX_INTERVAL_SECONDS).contains(&interval_seconds) {
            return Err(ScheduleError::InvalidInterval);
        }
        let revision = expected_revision.to_rfc3339_opts(SecondsFormat::AutoSi, true);
        let owner = owner.to_string();
        let flow = flow.to_string();
        let mut tx = self.pool.begin().await?;
        let snapshot: Option<(Value, DateTime<Utc>)> = sqlx::query_as(
            "SELECT data, updated_at FROM flows
             WHERE id = $1 AND user_id = $2 AND data->>'updated_at' = $3
             FOR SHARE",
        )
        .bind(&flow)
        .bind(&owner)
        .bind(&revision)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((_, updated_at)) = snapshot.filter(|(data, _)| eligible_literal(data)) else {
            return Ok(None);
        };
        let schedule = sqlx::query_as(
            "INSERT INTO workflow_interval_schedules
             (id, flow_id, owner_id, flow_revision, flow_updated_at, interval_seconds)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (flow_id, owner_id) DO NOTHING
             RETURNING id, flow_id, flow_revision, interval_seconds, generation, enabled, next_due_at",
        )
        .bind(Uuid::now_v7().to_string())
        .bind(&flow)
        .bind(&owner)
        .bind(&revision)
        .bind(updated_at)
        .bind(interval_seconds)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(schedule)
    }

    pub async fn get_owned(
        &self,
        owner: Uuid,
        schedule: Uuid,
    ) -> Result<Option<IntervalSchedule>, ScheduleError> {
        Ok(sqlx::query_as(
            "SELECT s.id, s.flow_id, s.flow_revision, s.interval_seconds, s.generation,
                    s.enabled, s.next_due_at
             FROM workflow_interval_schedules s JOIN flows f ON f.id = s.flow_id
             WHERE s.id = $1 AND s.owner_id = $2 AND f.user_id = $2",
        )
        .bind(schedule.to_string())
        .bind(owner.to_string())
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Explicit compare-and-set. Enabling schedules the first tick one interval
    /// in the future; disabling cannot be undone by a caller with an old token.
    /// A changed revision must be reconfigured, never silently picked up.
    pub async fn set_enabled(
        &self,
        owner: Uuid,
        schedule: Uuid,
        expected_generation: i64,
        enabled: bool,
    ) -> Result<Option<IntervalSchedule>, ScheduleError> {
        let query = format!(
            "{SELECT_LOCKABLE}
             WHERE s.id = $1 AND s.owner_id = $2 AND f.user_id = $2
                   AND s.generation = $3
             FOR SHARE OF f FOR UPDATE OF s"
        );
        let mut tx = self.pool.begin().await?;
        let locked: Option<LockedSchedule> = sqlx::query_as(&query)
            .bind(schedule.to_string())
            .bind(owner.to_string())
            .bind(expected_generation)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(locked) = locked else {
            return Ok(None);
        };
        if locked.enabled == enabled || (enabled && !locked.current()) {
            return Ok(None);
        }
        let updated = sqlx::query_as(
            "UPDATE workflow_interval_schedules
             SET enabled = $2, generation = generation + 1,
                 next_due_at = CASE WHEN $2 THEN clock_timestamp() + make_interval(secs => interval_seconds)
                                    ELSE NULL END
             WHERE id = $1
             RETURNING id, flow_id, flow_revision, interval_seconds, generation, enabled, next_due_at",
        )
        .bind(locked.id)
        .bind(enabled)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(updated))
    }

    /// Explicitly remove a schedule so the owner can create one for a new
    /// revision. Its planning receipts are removed by the database cascade.
    pub async fn remove_owned(
        &self,
        owner: Uuid,
        schedule: Uuid,
        expected_generation: i64,
    ) -> Result<bool, ScheduleError> {
        Ok(sqlx::query(
            "DELETE FROM workflow_interval_schedules s USING flows f
             WHERE s.id = $1 AND s.owner_id = $2 AND s.generation = $3
               AND f.id = s.flow_id AND f.user_id = $2",
        )
        .bind(schedule.to_string())
        .bind(owner.to_string())
        .bind(expected_generation)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Record at most one due occurrence. PostgreSQL owns the clock, the row
    /// locks, and the uniqueness constraint. An overdue schedule advances from
    /// the current time so a stop or restart never causes a catch-up burst.
    ///
    /// There is intentionally no workflow execution here. A later dispatcher
    /// must revalidate owner, generation and pinned revision before side effects.
    pub async fn tick_once(&self) -> Result<Tick, ScheduleError> {
        let mut tx = self.pool.begin().await?;
        let query = format!(
            "{SELECT_LOCKABLE}
             WHERE s.enabled AND s.next_due_at <= statement_timestamp()
             ORDER BY s.next_due_at, s.id LIMIT 1
             FOR SHARE OF f SKIP LOCKED FOR UPDATE OF s SKIP LOCKED"
        );
        let next: Option<LockedSchedule> = sqlx::query_as(&query).fetch_optional(&mut *tx).await?;
        let Some(next) = next else {
            return Ok(Tick::Idle);
        };
        if !next.current() {
            sqlx::query(
                "UPDATE workflow_interval_schedules
                 SET enabled = FALSE, next_due_at = NULL, generation = generation + 1 WHERE id = $1",
            )
            .bind(&next.id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Tick::Invalidated);
        }
        let due_at = next
            .next_due_at
            .expect("enabled schedules have a due timestamp");
        // Both the receipt and the cursor advance commit or roll back together.
        // Even if database state is restored with a repeated cursor, the unique
        // key keeps concurrent or duplicate observers from getting a second receipt.
        let receipt = sqlx::query_as(
            "INSERT INTO workflow_interval_occurrences
             (schedule_id, generation, due_at, flow_revision) VALUES ($1, $2, $3, $4)
             ON CONFLICT (schedule_id, generation, due_at) DO NOTHING
             RETURNING schedule_id, generation, due_at, recorded_at, flow_revision",
        )
        .bind(&next.id)
        .bind(next.generation)
        .bind(due_at)
        .bind(&next.flow_revision)
        .fetch_optional(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_interval_schedules
             SET next_due_at = clock_timestamp() + make_interval(secs => interval_seconds) WHERE id = $1",
        )
        .bind(&next.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match receipt {
            Some(receipt) => Tick::Recorded(receipt),
            None => Tick::AlreadyRecorded,
        })
    }
}

fn eligible_literal(stored: &Value) -> bool {
    fn empty_array(value: Option<&Value>) -> bool {
        value.is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
    }
    if !empty_array(stored.get("nodes"))
        || !empty_array(stored.get("edges"))
        || !empty_array(stored["config"].get("credentials"))
        || stored["config"]
            .get("env_vars")
            .is_some_and(|v| !v.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return false;
    }
    let canvas = &stored["metadata"]["positions"];
    if canvas.get("error_handler_id").is_some_and(|v| !v.is_null()) {
        return false;
    }
    let Some(nodes) = canvas["canvas_nodes"].as_array() else {
        return false;
    };
    if nodes.len() != 1 || !empty_array(canvas.get("canvas_edges")) {
        return false;
    }
    let node = &nodes[0];
    let data = &node["data"];
    if !node["id"].as_str().is_some_and(|id| !id.trim().is_empty())
        || data["type"].as_str() != Some("function")
    {
        return false;
    }
    let Some(config) = data["config"].as_object() else {
        return false;
    };
    let Some(literal) = config.get("outputValue").filter(|_| config.len() == 1) else {
        return false;
    };
    if literal.to_string().len() > 4096 {
        return false;
    }
    let mut pending = vec![literal];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) if text.starts_with("vault:") => return false,
            Value::Object(items) => pending.extend(items.values()),
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    true
}
