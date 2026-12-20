//! Durable planning and explicitly polled jobs for inert PostgreSQL intervals.
//!
//! A trusted caller must explicitly opt in to invoke `tick_once`. Every new
//! schedule is disabled. Receipt-only ticks remain distinct from job creation.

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

pub(crate) const PG_JOBS_MIGRATION: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_interval_jobs (
    id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL,
    generation BIGINT NOT NULL,
    due_at TIMESTAMPTZ NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'started', 'completed', 'failed', 'interrupted')),
    claim_token TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    UNIQUE (schedule_id, generation, due_at),
    FOREIGN KEY (schedule_id, generation, due_at)
        REFERENCES workflow_interval_occurrences(schedule_id, generation, due_at) ON DELETE CASCADE,
    CHECK ((state = 'started') = (claim_token IS NOT NULL)),
    CHECK (
        (state = 'queued' AND started_at IS NULL AND finished_at IS NULL)
        OR (state = 'started' AND started_at IS NOT NULL AND finished_at IS NULL)
        OR (state IN ('completed', 'failed', 'interrupted') AND finished_at IS NOT NULL)
    )
);

CREATE INDEX IF NOT EXISTS idx_workflow_interval_jobs_queue
    ON workflow_interval_jobs(created_at, id) WHERE state = 'queued';
CREATE UNIQUE INDEX IF NOT EXISTS idx_workflow_interval_jobs_inflight
    ON workflow_interval_jobs(schedule_id) WHERE state IN ('queued', 'started');
"#;

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("interval must be between 60 and 86400 seconds")]
    InvalidInterval,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct IntervalSchedule {
    pub id: String,
    pub flow_id: String,
    pub flow_revision: String,
    pub interval_seconds: i32,
    pub generation: i64,
    pub enabled: bool,
    pub next_due_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct IntervalOccurrence {
    pub schedule_id: String,
    pub generation: i64,
    pub due_at: DateTime<Utc>,
    pub recorded_at: DateTime<Utc>,
    pub flow_revision: String,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "result", content = "occurrence", rename_all = "snake_case")]
pub enum Tick {
    Idle,
    Invalidated,
    AlreadyRecorded,
    Recorded(IntervalOccurrence),
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct EnqueueTick {
    pub tick: Tick,
    pub job: Option<IntervalJob>,
    /// Nominal slots between the handled slot and the first future slot.
    pub skipped_slots: Option<i64>,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, sqlx::FromRow)]
pub struct IntervalJob {
    pub id: String,
    pub schedule_id: String,
    pub generation: i64,
    pub due_at: DateTime<Utc>,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub struct StartedIntervalJob {
    id: String,
    flow_id: String,
    literal: Value,
    claim_token: String,
}

impl StartedIntervalJob {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn flow_id(&self) -> &str {
        &self.flow_id
    }
    pub fn literal(&self) -> &Value {
        &self.literal
    }
}

pub enum IntervalClaim {
    Idle,
    Discarded { id: String },
    Started(StartedIntervalJob),
}

#[derive(Clone, Copy)]
pub enum IntervalJobOutcome {
    Completed,
    Failed,
    Interrupted,
}

impl IntervalJobOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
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

#[derive(sqlx::FromRow)]
struct LockedIntervalJob {
    id: String,
    job_generation: i64,
    current_flow: Value,
    flow_id: String,
    #[sqlx(flatten)]
    schedule: ClaimSchedule,
}

#[derive(sqlx::FromRow)]
struct ClaimSchedule {
    owner_id: String,
    flow_revision: String,
    flow_updated_at: DateTime<Utc>,
    generation: i64,
    enabled: bool,
    current_owner: Option<String>,
    current_revision: Option<String>,
    current_updated_at: DateTime<Utc>,
}

impl LockedIntervalJob {
    fn runnable(&self) -> bool {
        let s = &self.schedule;
        s.enabled
            && self.job_generation == s.generation
            && s.current_owner.as_deref() == Some(s.owner_id.as_str())
            && s.current_revision.as_deref() == Some(s.flow_revision.as_str())
            && s.current_updated_at == s.flow_updated_at
    }
}

const JOB_FIELDS: &str =
    "id, schedule_id, generation, due_at, state, created_at, started_at, finished_at";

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
        let updated: IntervalSchedule = sqlx::query_as(
            "UPDATE workflow_interval_schedules
             SET enabled = $2, generation = generation + 1,
                 next_due_at = CASE WHEN $2 THEN clock_timestamp() + make_interval(secs => interval_seconds)
                                    ELSE NULL END
             WHERE id = $1
             RETURNING id, flow_id, flow_revision, interval_seconds, generation, enabled, next_due_at",
        )
        .bind(&locked.id)
        .bind(enabled)
        .fetch_one(&mut *tx)
        .await?;
        if !enabled {
            interrupt_queued(&mut tx, &updated.id).await?;
        }
        tx.commit().await?;
        Ok(Some(updated))
    }

    /// Remove an owned schedule only when no job is marked started.
    /// This never clears an unknown outcome or allows that job to be replayed.
    pub async fn remove_owned(
        &self,
        owner: Uuid,
        schedule: Uuid,
        expected_generation: i64,
    ) -> Result<bool, ScheduleError> {
        let mut tx = self.pool.begin().await?;
        let selected: Option<String> = sqlx::query_scalar(
            "SELECT s.id FROM workflow_interval_schedules s JOIN flows f ON f.id = s.flow_id
             WHERE s.id = $1 AND s.owner_id = $2 AND s.generation = $3 AND f.user_id = $2
             FOR SHARE OF f FOR UPDATE OF s",
        )
        .bind(schedule.to_string())
        .bind(owner.to_string())
        .bind(expected_generation)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = selected else { return Ok(false) };
        let removed = sqlx::query(
            "DELETE FROM workflow_interval_schedules s WHERE s.id = $1
             AND NOT EXISTS (SELECT 1 FROM workflow_interval_jobs j
                             WHERE j.schedule_id = s.id AND j.state = 'started')",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(removed)
    }

    /// Record at most one due occurrence. PostgreSQL owns the clock, the row
    /// locks, and the uniqueness constraint. An overdue schedule advances from
    /// its existing cadence to the first future slot, without a catch-up burst.
    ///
    /// There is intentionally no workflow execution here. A later dispatcher
    /// must revalidate owner, generation and pinned revision before side effects.
    pub async fn tick_once(&self) -> Result<Tick, ScheduleError> {
        Ok(self.plan_once(false).await?.tick)
    }

    /// Explicitly plan one due receipt and, if the schedule has no pending or
    /// running job, enqueue its inert job in the same transaction.
    pub async fn enqueue_once(&self) -> Result<EnqueueTick, ScheduleError> {
        self.plan_once(true).await
    }

    async fn plan_once(&self, enqueue: bool) -> Result<EnqueueTick, ScheduleError> {
        let mut tx = self.pool.begin().await?;
        let query = format!(
            "{SELECT_LOCKABLE}
             WHERE s.enabled AND s.next_due_at <= statement_timestamp()
             ORDER BY s.next_due_at, s.id LIMIT 1
             FOR SHARE OF f SKIP LOCKED FOR UPDATE OF s SKIP LOCKED"
        );
        let next: Option<LockedSchedule> = sqlx::query_as(&query).fetch_optional(&mut *tx).await?;
        let Some(next) = next else {
            return Ok(EnqueueTick {
                tick: Tick::Idle,
                job: None,
                skipped_slots: None,
            });
        };
        if !next.current() {
            sqlx::query(
                "UPDATE workflow_interval_schedules
                 SET enabled = FALSE, next_due_at = NULL, generation = generation + 1 WHERE id = $1",
            )
            .bind(&next.id)
            .execute(&mut *tx)
            .await?;
            interrupt_queued(&mut tx, &next.id).await?;
            tx.commit().await?;
            return Ok(EnqueueTick {
                tick: Tick::Invalidated,
                job: None,
                skipped_slots: None,
            });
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
        let job = if enqueue && receipt.is_some() {
            let insert = format!(
                "INSERT INTO workflow_interval_jobs
                (id, schedule_id, generation, due_at, state)
                VALUES ($1, $2, $3, $4, 'queued') ON CONFLICT DO NOTHING RETURNING {JOB_FIELDS}"
            );
            sqlx::query_as(&insert)
                .bind(Uuid::now_v7().to_string())
                .bind(&next.id)
                .bind(next.generation)
                .bind(due_at)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };
        // Read the DB clock once after receipt/job insertion. Advance from the
        // persisted nominal slot, not from poll time. Whole elapsed periods
        // after that slot are skipped, including an exactly-on-grid current slot.
        let skipped_slots: i64 = sqlx::query_scalar(
            "WITH observed AS MATERIALIZED (SELECT clock_timestamp() AS at),
                  cadence AS (
                      SELECT GREATEST(0, floor(extract(epoch FROM (observed.at - s.next_due_at))
                                       / s.interval_seconds))::bigint AS skipped
                      FROM workflow_interval_schedules s CROSS JOIN observed WHERE s.id = $1
                  )
             UPDATE workflow_interval_schedules s
             SET next_due_at = s.next_due_at + make_interval(
                 secs => ((cadence.skipped + 1) * s.interval_seconds)::double precision)
             FROM cadence WHERE s.id = $1 RETURNING cadence.skipped",
        )
        .bind(&next.id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(EnqueueTick {
            tick: match receipt {
                Some(receipt) => Tick::Recorded(receipt),
                None => Tick::AlreadyRecorded,
            },
            job,
            skipped_slots: Some(skipped_slots),
        })
    }

    /// Start at most one queued job. The queue row, current flow and schedule
    /// are locked together; this transition authorizes only the exact pinned
    /// literal. Revocation that wins before this transaction cannot run the job.
    /// Once started, the job is never put back in the queue, even after a crash.
    pub async fn start_one(&self) -> Result<IntervalClaim, ScheduleError> {
        let mut tx = self.pool.begin().await?;
        let job: Option<LockedIntervalJob> = sqlx::query_as(
            "SELECT j.id, j.generation AS job_generation, f.data AS current_flow, s.flow_id,
                    s.owner_id, s.flow_revision, s.flow_updated_at, s.generation, s.enabled,
                    f.user_id AS current_owner, f.data->>'updated_at' AS current_revision,
                    f.updated_at AS current_updated_at
             FROM workflow_interval_jobs j
             JOIN workflow_interval_schedules s ON s.id = j.schedule_id
             JOIN flows f ON f.id = s.flow_id
             WHERE j.state = 'queued' ORDER BY j.created_at, j.id LIMIT 1
             FOR SHARE OF f SKIP LOCKED FOR UPDATE OF s, j SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(job) = job else {
            return Ok(IntervalClaim::Idle);
        };
        let literal = literal_value(&job.current_flow).filter(|_| job.runnable());
        let Some(literal) = literal else {
            sqlx::query(
                "UPDATE workflow_interval_jobs SET state = 'interrupted', finished_at = clock_timestamp()
                 WHERE id = $1",
            ).bind(&job.id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(IntervalClaim::Discarded { id: job.id });
        };

        let claim_token = Uuid::now_v7().to_string();
        sqlx::query(
            "UPDATE workflow_interval_jobs SET state = 'started', claim_token = $2,
                    started_at = clock_timestamp() WHERE id = $1",
        )
        .bind(&job.id)
        .bind(&claim_token)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(IntervalClaim::Started(StartedIntervalJob {
            id: job.id,
            flow_id: job.flow_id,
            literal: literal.clone(),
            claim_token,
        }))
    }

    pub async fn finish_started(
        &self,
        job: &StartedIntervalJob,
        outcome: IntervalJobOutcome,
    ) -> Result<bool, ScheduleError> {
        Ok(sqlx::query(
            "UPDATE workflow_interval_jobs SET state = $3, claim_token = NULL,
                    finished_at = clock_timestamp()
             WHERE id = $1 AND claim_token = $2 AND state = 'started'",
        )
        .bind(&job.id)
        .bind(&job.claim_token)
        .bind(outcome.as_str())
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1)
    }

    /// Inspect recent receipt jobs, including a crash-left started job.
    /// No result contains its claim token or literal workflow data.
    pub async fn jobs_owned(
        &self,
        owner: Uuid,
        schedule: Uuid,
    ) -> Result<Vec<IntervalJob>, ScheduleError> {
        Ok(sqlx::query_as(
            "SELECT j.id, j.schedule_id, j.generation, j.due_at, j.state, j.created_at,
                    j.started_at, j.finished_at
             FROM workflow_interval_jobs j
             JOIN workflow_interval_schedules s ON s.id = j.schedule_id
             JOIN flows f ON f.id = s.flow_id
             WHERE s.id = $1 AND s.owner_id = $2 AND f.user_id = $2
             ORDER BY j.created_at DESC, j.id DESC LIMIT 20",
        )
        .bind(schedule.to_string())
        .bind(owner.to_string())
        .fetch_all(&self.pool)
        .await?)
    }
}

async fn interrupt_queued(tx: &mut sqlx::PgConnection, schedule: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE workflow_interval_jobs SET state = 'interrupted', finished_at = clock_timestamp()
         WHERE schedule_id = $1 AND state = 'queued'",
    )
    .bind(schedule)
    .execute(tx)
    .await?;
    Ok(())
}

fn eligible_literal(stored: &Value) -> bool {
    literal_value(stored).is_some()
}

fn literal_value(stored: &Value) -> Option<&Value> {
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
        return None;
    }
    let canvas = &stored["metadata"]["positions"];
    if canvas.get("error_handler_id").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let Some(nodes) = canvas["canvas_nodes"].as_array() else {
        return None;
    };
    if nodes.len() != 1 || !empty_array(canvas.get("canvas_edges")) {
        return None;
    }
    let node = &nodes[0];
    let data = &node["data"];
    if !node["id"].as_str().is_some_and(|id| !id.trim().is_empty())
        || data["type"].as_str() != Some("function")
    {
        return None;
    }
    let Some(config) = data["config"].as_object() else {
        return None;
    };
    let Some(literal) = config.get("outputValue").filter(|_| config.len() == 1) else {
        return None;
    };
    if literal.to_string().len() > 4096 {
        return None;
    }
    let mut pending = vec![literal];
    while let Some(value) = pending.pop() {
        match value {
            Value::String(text) if text.starts_with("vault:") => return None,
            Value::Object(items) => pending.extend(items.values()),
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    Some(literal)
}
