use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Barrier;
use uuid::Uuid;
use z8run_core::flow::Flow;
use z8run_storage::{
    job_queue::{JobOutcome, JobQueue, SqliteJobQueue},
    repository::{FlowRepository, UserRecord, UserRepository},
    sqlite::SqliteStorage,
};

struct TestDb(PathBuf);
impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_retains_queued_job_and_concurrent_workers_get_one_fenced_claim() {
    let db = TestDb(std::env::temp_dir().join(format!("z8run-test-{}.sqlite", Uuid::now_v7())));
    let options = SqliteConnectOptions::new()
        .filename(&db.0)
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options.clone())
        .await
        .unwrap();
    let storage = SqliteStorage::from_pool(pool.clone());
    storage.migrate().await.unwrap();
    let owner = Uuid::now_v7();
    let stranger = Uuid::now_v7();
    let now = chrono::Utc::now();
    storage
        .create_user(&UserRecord {
            id: owner,
            email: "queue@example.test".into(),
            username: "queue".into(),
            password_hash: "test-fixture".into(),
            roles: vec![],
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let flow = Flow::new("future job");
    storage.save_flow_with_user(&flow, owner).await.unwrap();

    let queue = SqliteJobQueue(pool.clone());
    assert!(queue
        .enqueue(flow.id, stranger, "v1")
        .await
        .unwrap()
        .is_none());
    let original = queue.enqueue(flow.id, owner, "v1").await.unwrap().unwrap();
    let id: Uuid = original.id.parse().unwrap();
    assert_eq!(original.state, "queued");
    assert!(queue.get_owned(id, stranger).await.unwrap().is_none());
    pool.close().await;

    // Fresh pool, same on-disk database.
    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap();
    let queue = Arc::new(SqliteJobQueue(pool.clone()));
    assert_eq!(
        queue.get_owned(id, owner).await.unwrap().unwrap().state,
        "queued"
    );
    let barrier = Arc::new(Barrier::new(8));
    let mut racers = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (queue, barrier) = (queue.clone(), barrier.clone());
        racers.spawn(async move {
            barrier.wait().await;
            queue.claim().await.unwrap()
        });
    }
    let mut claims = Vec::new();
    while let Some(result) = racers.join_next().await {
        claims.extend(result.unwrap());
    }
    assert_eq!(claims.len(), 1);
    let mut claim = claims.pop().unwrap();
    assert_eq!(claim.id, original.id);
    assert_eq!(claim.flow_revision, "v1");
    let valid_token = std::mem::replace(&mut claim.lease_token, Uuid::now_v7().to_string());
    assert!(!queue.renew(&claim).await.unwrap());
    assert!(!queue.finish(&claim, JobOutcome::Completed).await.unwrap());
    claim.lease_token = valid_token;
    assert!(queue.renew(&claim).await.unwrap());
    assert!(queue.finish(&claim, JobOutcome::Completed).await.unwrap());
    assert!(!queue.finish(&claim, JobOutcome::Failed).await.unwrap());
    assert_eq!(
        queue.get_owned(id, owner).await.unwrap().unwrap().state,
        "completed"
    );

    let second = queue.enqueue(flow.id, owner, "v2").await.unwrap().unwrap();
    let claim = queue.claim().await.unwrap().unwrap();
    assert_eq!(claim.id, second.id);
    sqlx::query("UPDATE workflow_jobs SET lease_until_ms = 0 WHERE id = ?1")
        .bind(&claim.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!queue.renew(&claim).await.unwrap());
    assert!(!queue.finish(&claim, JobOutcome::Completed).await.unwrap());
    assert_eq!(queue.interrupt_expired().await.unwrap(), 1);
    assert_eq!(queue.interrupt_expired().await.unwrap(), 0);
    assert!(queue.claim().await.unwrap().is_none());
    assert_eq!(
        queue
            .get_owned(second.id.parse().unwrap(), owner)
            .await
            .unwrap()
            .unwrap()
            .state,
        "interrupted"
    );
    pool.close().await;
}
