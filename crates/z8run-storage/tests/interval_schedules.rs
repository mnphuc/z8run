use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Barrier;
use uuid::Uuid;
use z8run_core::flow::Flow;
use z8run_storage::{
    interval_schedules::{PgIntervalSchedules, ScheduleError, Tick},
    postgres::PgStorage,
    repository::{FlowRepository, UserRecord, UserRepository},
};

async fn create_user(db: &PgStorage, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = Utc::now();
    db.create_user(&UserRecord {
        id,
        email: format!("{name}@example.test"),
        username: name.to_string(),
        password_hash: "fixture-db-only".into(),
        roles: vec![],
        created_at: now,
        updated_at: now,
    })
    .await
    .unwrap();
    id
}

fn literal_flow() -> Flow {
    let mut flow = Flow::new("Inert fixture");
    flow.metadata.positions.insert(
        "canvas_nodes".into(),
        json!([{"id":"literal","data":{"type":"function","config":{"outputValue":{"value":3}}}}]),
    );
    flow.metadata
        .positions
        .insert("canvas_edges".into(), json!([]));
    flow
}

async fn past(pool: &PgPool, schedule: Uuid) -> chrono::DateTime<Utc> {
    sqlx::query_scalar(
        "UPDATE workflow_interval_schedules
         SET next_due_at = clock_timestamp() - interval '10 minutes'
         WHERE id = $1 RETURNING next_due_at",
    )
    .bind(schedule.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn occurrences(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM workflow_interval_occurrences")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_interval_planner_is_disabled_by_default_and_fences_occurrences() {
    let Ok(url) = std::env::var("Z8_TEST_POSTGRES_URL") else {
        eprintln!("interval schedule integration requires Z8_TEST_POSTGRES_URL");
        return;
    };
    assert!(
        url.parse::<sqlx::postgres::PgConnectOptions>()
            .ok()
            .and_then(|options| options.get_database().map(str::to_owned))
            .is_some_and(|name| name.ends_with("_test")),
        "interval schedule fixture requires a disposable *_test database",
    );

    let database = PgStorage::new(&url).await.unwrap();
    database.migrate().await.unwrap();
    // Re-running the migrator must not recreate or modify existing data.
    database.migrate().await.unwrap();
    let migration_versions: Vec<i32> = sqlx::query_scalar(
        "SELECT version FROM schema_migrations WHERE version IN (9, 10, 11, 12, 13, 14) ORDER BY version",
    )
    .fetch_all(database.pool())
    .await
    .unwrap();
    assert_eq!(
        migration_versions,
        [9, 10, 11, 12, 13, 14],
        "retry, intervals and Google grants coexist"
    );

    let owner = create_user(&database, "schedule-owner").await;
    let stranger = create_user(&database, "schedule-stranger").await;
    let mut flow = literal_flow();
    database.save_flow_with_user(&flow, owner).await.unwrap();
    let schedules = PgIntervalSchedules::new(database.pool().clone());

    assert!(matches!(
        schedules
            .create_disabled(owner, flow.id, flow.updated_at, 59)
            .await,
        Err(ScheduleError::InvalidInterval)
    ));
    assert!(matches!(
        schedules
            .create_disabled(owner, flow.id, flow.updated_at, 86401)
            .await,
        Err(ScheduleError::InvalidInterval)
    ));
    assert!(schedules
        .create_disabled(stranger, flow.id, flow.updated_at, 60)
        .await
        .unwrap()
        .is_none());
    assert!(schedules
        .create_disabled(owner, flow.id, flow.updated_at - Duration::seconds(1), 60)
        .await
        .unwrap()
        .is_none());
    for config in [
        json!({"type":"http-request","config":{"url":"https://example.invalid"}}),
        json!({"type":"function","config":{"template":{"unsafe":"{input}"}}}),
        json!({"type":"function","config":{"outputValue":{"nested":["vault:fixture"]}}}),
    ] {
        let mut rejected = literal_flow();
        rejected.metadata.positions["canvas_nodes"] = json!([{"id":"unsafe","data":config}]);
        database
            .save_flow_with_user(&rejected, owner)
            .await
            .unwrap();
        assert!(schedules
            .create_disabled(owner, rejected.id, rejected.updated_at, 60)
            .await
            .unwrap()
            .is_none());
    }

    let disabled = schedules
        .create_disabled(owner, flow.id, flow.updated_at, 60)
        .await
        .unwrap()
        .unwrap();
    // Simulate a populated V13 PostgreSQL schema, then apply V14 twice.
    // A normal disabled schedule survives with no child pin or activation.
    sqlx::query(
        "ALTER TABLE workflow_interval_schedules
         DROP CONSTRAINT workflow_interval_child_pin, DROP COLUMN child_flow_id,
         DROP COLUMN child_flow_revision, DROP COLUMN child_flow_updated_at",
    )
    .execute(database.pool())
    .await
    .unwrap();
    sqlx::query("DELETE FROM schema_migrations WHERE version = 14")
        .execute(database.pool())
        .await
        .unwrap();
    database.migrate().await.unwrap();
    database.migrate().await.unwrap();
    assert_eq!(
        schedules
            .get_owned(owner, disabled.id.parse().unwrap())
            .await
            .unwrap(),
        Some(disabled.clone())
    );
    let id: Uuid = disabled.id.parse().unwrap();
    assert!(!disabled.enabled && disabled.next_due_at.is_none());
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);
    assert!(schedules
        .create_disabled(owner, flow.id, flow.updated_at, 60)
        .await
        .unwrap()
        .is_none());
    assert!(schedules.get_owned(stranger, id).await.unwrap().is_none());
    assert!(schedules
        .set_enabled(stranger, id, disabled.generation, true)
        .await
        .unwrap()
        .is_none());
    assert!(!schedules
        .remove_owned(stranger, id, disabled.generation)
        .await
        .unwrap());
    let enabled = schedules
        .set_enabled(owner, id, disabled.generation, true)
        .await
        .unwrap()
        .unwrap();
    assert!(enabled.enabled && enabled.next_due_at.is_some());
    assert!(schedules
        .set_enabled(owner, id, disabled.generation, false)
        .await
        .unwrap()
        .is_none());
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);
    let old_due = past(database.pool(), id).await;
    database.pool().close().await;

    // A new pool and planner process can continue the same durable cursor.
    let database = PgStorage::new(&url).await.unwrap();
    let pool = database.pool();
    let schedules = Arc::new(PgIntervalSchedules::new(pool.clone()));
    assert_eq!(
        schedules
            .get_owned(owner, id)
            .await
            .unwrap()
            .unwrap()
            .next_due_at,
        Some(old_due)
    );
    // A deliberate fixture-only constraint faults the cursor write after the
    // receipt INSERT. Both must roll back together, so the due slot survives.
    sqlx::query(
        "ALTER TABLE workflow_interval_schedules ADD CONSTRAINT fixture_reject_cursor
         CHECK (next_due_at <= TIMESTAMPTZ '2000-01-01') NOT VALID",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(schedules.tick_once().await.is_err());
    assert_eq!(occurrences(pool).await, 0);
    assert_eq!(
        schedules
            .get_owned(owner, id)
            .await
            .unwrap()
            .unwrap()
            .next_due_at,
        Some(old_due),
    );
    sqlx::query("ALTER TABLE workflow_interval_schedules DROP CONSTRAINT fixture_reject_cursor")
        .execute(pool)
        .await
        .unwrap();
    let races = 8;
    let barrier = Arc::new(Barrier::new(races));
    let mut runners = tokio::task::JoinSet::new();
    for _ in 0..races {
        let schedules = schedules.clone();
        let barrier = barrier.clone();
        runners.spawn(async move {
            barrier.wait().await;
            schedules.tick_once().await.unwrap()
        });
    }
    let mut receipts = Vec::new();
    while let Some(runner) = runners.join_next().await {
        match runner.unwrap() {
            Tick::Recorded(value) => receipts.push(value),
            Tick::Idle => {}
            unexpected => panic!("unexpected {unexpected:?}"),
        }
    }
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].due_at, old_due);
    assert_eq!(receipts[0].generation, enabled.generation);
    assert_eq!(receipts[0].flow_revision, enabled.flow_revision);
    assert_eq!(occurrences(pool).await, 1);
    let next_due = schedules
        .get_owned(owner, id)
        .await
        .unwrap()
        .unwrap()
        .next_due_at
        .unwrap();
    assert!(
        next_due > Utc::now(),
        "overdue occurrences must not burst on restart"
    );
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);

    // An already recorded nominal slot can't produce a second receipt.
    sqlx::query("UPDATE workflow_interval_schedules SET next_due_at = $2 WHERE id = $1")
        .bind(id.to_string())
        .bind(old_due)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::AlreadyRecorded);
    assert_eq!(occurrences(pool).await, 1);

    // If disabling owns the lock before a concurrent poll, it can't claim.
    past(pool, id).await;
    let mut tx = pool.begin().await.unwrap();
    let disabled_generation: i64 = sqlx::query_scalar(
        "UPDATE workflow_interval_schedules SET enabled = FALSE, next_due_at = NULL,
         generation = generation + 1 WHERE id = $1 RETURNING generation",
    )
    .bind(id.to_string())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);
    assert_eq!(occurrences(pool).await, 1);
    tx.commit().await.unwrap();
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);
    assert!(schedules
        .set_enabled(owner, id, enabled.generation, true)
        .await
        .unwrap()
        .is_none());
    assert!(!schedules
        .remove_owned(owner, id, enabled.generation)
        .await
        .unwrap());

    let current = schedules
        .set_enabled(owner, id, disabled_generation, true)
        .await
        .unwrap()
        .unwrap();
    past(pool, id).await;
    // Even if the JSON revision string is reused, a saved write invalidates the pin.
    flow.name = "Changed after activation".into();
    database.save_flow_with_user(&flow, owner).await.unwrap();
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Invalidated);
    assert_eq!(occurrences(pool).await, 1);
    let stale = schedules.get_owned(owner, id).await.unwrap().unwrap();
    assert!(!stale.enabled && stale.generation > current.generation);
    assert!(schedules
        .set_enabled(owner, id, stale.generation, true)
        .await
        .unwrap()
        .is_none());
    assert!(schedules
        .remove_owned(owner, id, stale.generation)
        .await
        .unwrap());
    assert_eq!(occurrences(pool).await, 0);

    let schedule = schedules
        .create_disabled(owner, flow.id, flow.updated_at, 60)
        .await
        .unwrap()
        .unwrap();
    let id: Uuid = schedule.id.parse().unwrap();
    schedules
        .set_enabled(owner, id, schedule.generation, true)
        .await
        .unwrap()
        .unwrap();
    past(pool, id).await;
    sqlx::query("UPDATE flows SET user_id = $2 WHERE id = $1")
        .bind(flow.id.to_string())
        .bind(stranger.to_string())
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Invalidated);
    assert!(schedules.get_owned(owner, id).await.unwrap().is_none());
    assert!(schedules.get_owned(stranger, id).await.unwrap().is_none());
    assert_eq!(occurrences(pool).await, 0);
    // The new owner can explicitly plan their own schedule. Deleting the
    // flow before it is polled removes both schedules without any receipt.
    let transferred = schedules
        .create_disabled(stranger, flow.id, flow.updated_at, 60)
        .await
        .unwrap()
        .unwrap();
    let transferred_id = transferred.id.parse().unwrap();
    schedules
        .set_enabled(stranger, transferred_id, transferred.generation, true)
        .await
        .unwrap()
        .unwrap();
    past(pool, transferred_id).await;
    database
        .delete_flow_for_user(flow.id, stranger)
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workflow_interval_schedules")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(schedules.tick_once().await.unwrap(), Tick::Idle);
    assert_eq!(occurrences(pool).await, 0);
    for table in ["executions", "workflow_jobs"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "planner must never enqueue or execute workflows");
    }
}
