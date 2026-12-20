use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::PathBuf;
use uuid::Uuid;
use z8run_core::flow::Flow;
use z8run_storage::{
    repository::{ExecutionRepository, FlowRepository, UserRecord, UserRepository},
    retry_revision::RetryRevision,
    sqlite::SqliteStorage,
};

struct TestDb(PathBuf);
impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn retry_revisions_survive_reopen_and_are_bounded_owner_scoped_and_deleted_with_the_flow() {
    let db = TestDb(std::env::temp_dir().join(format!("z8run-revision-{}.sqlite", Uuid::now_v7())));
    let options = SqliteConnectOptions::new()
        .filename(&db.0)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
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
            email: "retry@example.test".into(),
            username: "retry".into(),
            password_hash: "fixture".into(),
            roles: vec![],
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let flow = Flow::new("captured run");
    storage.save_flow_with_user(&flow, owner).await.unwrap();
    let test_revision = RetryRevision {
        revision: now.to_rfc3339(),
        graph: r#"{"version":1,"fixture":true}"#.into(),
    };
    assert!(!storage
        .remember_retry_revision(flow.id, stranger, Uuid::now_v7(), &test_revision)
        .await
        .unwrap());

    let mut traces = Vec::new();
    for _ in 0..11 {
        let trace = Uuid::now_v7();
        assert!(storage
            .remember_retry_revision(flow.id, owner, trace, &test_revision)
            .await
            .unwrap());
        traces.push(trace);
    }
    assert!(
        storage
            .remember_retry_revision(flow.id, owner, traces[10], &test_revision)
            .await
            .is_err(),
        "a retained trace cannot be overwritten"
    );
    pool.close().await;

    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    let storage = SqliteStorage::from_pool(pool.clone());
    let retained: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM retry_revisions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(retained, 10);
    assert!(storage
        .load_retry_revision(flow.id, owner, traces[0])
        .await
        .unwrap()
        .is_none());
    assert!(storage
        .load_retry_revision(flow.id, stranger, traces[10])
        .await
        .unwrap()
        .is_none());
    let record = storage
        .load_retry_revision(flow.id, owner, traces[10])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.graph, test_revision.graph);
    assert_eq!(record.revision, test_revision.revision);
    storage.delete_flow_for_user(flow.id, owner).await.unwrap();
    let after_delete: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM retry_revisions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after_delete, 0);
    pool.close().await;
}
