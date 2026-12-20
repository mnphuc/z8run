use serde_json::{json, Value};
use sqlx::{postgres::PgConnectOptions, PgPool};
use std::{path::PathBuf, sync::Arc};
use tokio::{process::Command, sync::Barrier};
use z8run_core::flow::Flow;
use z8run_storage::{
    interval_schedules::{IntervalClaim, PgIntervalSchedules},
    postgres::PgStorage,
    repository::{FlowRepository, UserRecord, UserRepository},
};

struct Cli {
    workdir: PathBuf,
    database_url: String,
}

impl Cli {
    fn process(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_z8run"));
        cmd.current_dir(&self.workdir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("Z8_DB_URL", &self.database_url)
            .arg("interval-schedule")
            .args(args);
        cmd
    }

    async fn command(&self, args: &[&str]) -> std::process::Output {
        self.process(args)
            .output()
            .await
            .expect("launch CLI operator command")
    }

    async fn call(&self, args: &[&str]) -> Value {
        let output = self.command(args).await;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("the command returns JSON")
    }

    async fn configure(&self, owner: &str, flow: &Flow) -> String {
        let flow_id = flow.id.to_string();
        let revision = flow.updated_at.to_rfc3339();
        let created = self
            .call(&[
                "create-disabled",
                "--owner",
                owner,
                "--flow",
                &flow_id,
                "--revision",
                &revision,
                "--seconds",
                "60",
            ])
            .await;
        assert_eq!(created["enabled"], false);
        assert_eq!(created["next_due_at"], Value::Null);
        let id = created["id"].as_str().expect("schedule id").to_owned();
        assert_eq!(self.enable(owner, &id, 1).await["generation"], 2);
        id
    }

    #[cfg(unix)]
    async fn run_loop(&self) -> RunningLoop {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut child = self
            .process(&["run-loop", "--poll-ms", "100"])
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            out.read_line(&mut ready),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ready).unwrap(),
            json!({"event":"ready"})
        );
        RunningLoop { child, out }
    }

    async fn enable(&self, owner: &str, id: &str, generation: i64) -> Value {
        self.call(&[
            "enable",
            "--owner",
            owner,
            "--schedule",
            id,
            "--generation",
            &generation.to_string(),
        ])
        .await
    }
}

impl Drop for Cli {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.workdir);
    }
}

fn literal_flow() -> Flow {
    let mut flow = Flow::new("Inert interval fixture");
    flow.metadata.positions.insert(
        "canvas_nodes".into(),
        json!([{"id":"literal","data":{"type":"function","config":{"outputValue":{"value":3}}}}]),
    );
    flow.metadata
        .positions
        .insert("canvas_edges".into(), json!([]));
    flow
}

async fn late(pool: &PgPool, schedule: &str, seconds: f64) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar(
        "UPDATE workflow_interval_schedules
         SET next_due_at = clock_timestamp() - make_interval(secs => $2)
         WHERE id = $1 RETURNING next_due_at",
    )
    .bind(schedule)
    .bind(seconds)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn due(pool: &PgPool, schedule: &str) -> chrono::DateTime<chrono::Utc> {
    late(pool, schedule, 608.0).await
}

async fn cursor(pool: &PgPool, schedule: &str) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("SELECT next_due_at FROM workflow_interval_schedules WHERE id = $1")
        .bind(schedule)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn count(pool: &PgPool, name: &str) -> i64 {
    let query = match name {
        "receipts" => "SELECT COUNT(*) FROM workflow_interval_occurrences",
        "jobs" => "SELECT COUNT(*) FROM workflow_interval_jobs",
        "manual jobs" => "SELECT COUNT(*) FROM workflow_jobs",
        "editor executions" => "SELECT COUNT(*) FROM executions",
        _ => unreachable!(),
    };
    sqlx::query_scalar(query).fetch_one(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_cli_bridges_receipts_to_inert_execution_once_and_never_replays_a_started_job() {
    let Ok(url) = std::env::var("Z8_TEST_POSTGRES_SCHEDULER_URL") else {
        eprintln!("interval CLI integration requires Z8_TEST_POSTGRES_SCHEDULER_URL");
        return;
    };
    assert!(url
        .parse::<PgConnectOptions>()
        .ok()
        .and_then(|o| o.get_database().map(str::to_owned))
        .is_some_and(|name| name.ends_with("_test")));
    let db = PgStorage::new(&url).await.unwrap();
    db.migrate().await.unwrap();
    let pool = db.pool();
    let cli = Arc::new(Cli {
        workdir: std::env::temp_dir().join(format!("z8-interval-cli-{}", Flow::new("sandbox").id)),
        database_url: url,
    });
    std::fs::create_dir(&cli.workdir).unwrap();
    let owner = Flow::new("owner id").id;
    let owner_text = owner.to_string();
    let time = chrono::Utc::now();
    db.create_user(&UserRecord {
        id: owner,
        email: "schedule-cli@example.test".into(),
        username: "schedule-cli-owner".into(),
        password_hash: "only-a-disposable-fixture".into(),
        roles: vec![],
        created_at: time,
        updated_at: time,
    })
    .await
    .unwrap();
    let mut flow = literal_flow();
    db.save_flow_with_user(&flow, owner).await.unwrap();
    let schedule = cli.configure(&owner_text, &flow).await;
    assert_eq!(cli.call(&["tick"]).await["tick"]["result"], "idle");
    let old_due = due(pool, &schedule).await;

    // A failed job insertion must not leave a receipt or advance the cursor.
    sqlx::query(
        "ALTER TABLE workflow_interval_jobs ADD CONSTRAINT fixture_reject_queue
                CHECK (state <> 'queued') NOT VALID",
    )
    .execute(pool)
    .await
    .unwrap();
    let failed = cli.command(&["tick"]).await;
    assert!(!failed.status.success());
    assert_eq!(count(pool, "receipts").await, 0);
    assert_eq!(count(pool, "jobs").await, 0);
    let still_due: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT next_due_at FROM workflow_interval_schedules WHERE id = $1")
            .bind(&schedule)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(still_due, old_due);
    sqlx::query("ALTER TABLE workflow_interval_jobs DROP CONSTRAINT fixture_reject_queue")
        .execute(pool)
        .await
        .unwrap();

    // Each CLI poller is a different process with a fresh PostgreSQL pool.
    let barrier = Arc::new(Barrier::new(8));
    let mut racers = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let cli = cli.clone();
        let barrier = barrier.clone();
        racers.spawn(async move {
            barrier.wait().await;
            cli.call(&["tick"]).await
        });
    }
    let mut queued = Vec::new();
    while let Some(response) = racers.join_next().await {
        let response = response.unwrap();
        if !response["job"].is_null() {
            assert_eq!(response["skipped_slots"], 10);
            queued.push(response["job"]["id"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(queued.len(), 1);
    assert_eq!(count(pool, "receipts").await, 1);
    assert_eq!(count(pool, "jobs").await, 1);
    assert_eq!(
        cursor(pool, &schedule).await,
        old_due + chrono::Duration::seconds(660)
    );
    assert_eq!(cli.call(&["tick"]).await["tick"]["result"], "idle");
    let (one, two) = tokio::join!(cli.call(&["run-one"]), cli.call(&["run-one"]));
    let results = [one, two];
    assert!(results.iter().any(|r| r["state"] == "idle"));
    assert!(results
        .iter()
        .any(|r| r["state"] == "completed" && r["id"] == queued[0]));

    // An exact replay of the nominal slot cannot create another job.
    sqlx::query("UPDATE workflow_interval_schedules SET next_due_at = $2 WHERE id = $1")
        .bind(&schedule)
        .bind(old_due)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        cli.call(&["tick"]).await["tick"]["result"],
        "already_recorded"
    );
    assert_eq!(count(pool, "jobs").await, 1);

    // V10 receipt-only operation remains available and doesn't create work.
    let old_due = due(pool, &schedule).await;
    PgIntervalSchedules::new(pool.clone())
        .tick_once()
        .await
        .unwrap();
    sqlx::query("UPDATE workflow_interval_schedules SET next_due_at = $2 WHERE id = $1")
        .bind(&schedule)
        .bind(old_due)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        cli.call(&["tick"]).await["tick"]["result"],
        "already_recorded"
    );
    assert_eq!(count(pool, "jobs").await, 1);

    // Eight seconds late on a 60-second grid must not introduce drift.
    // Delay into the next minute deliberately, to distinguish observed+60.
    let eight_seconds_late = late(pool, &schedule, 8.0).await;
    let pending = cli.call(&["tick"]).await;
    assert_eq!(pending["skipped_slots"], 0);
    assert_eq!(
        cursor(pool, &schedule).await,
        eight_seconds_late + chrono::Duration::seconds(60)
    );
    assert_eq!(cli.call(&["tick"]).await["tick"]["result"], "idle");
    // Explicit disable fences the pending slot without invoking the engine.
    let pending_id = pending["job"]["id"].as_str().unwrap();
    let disabled = cli
        .call(&[
            "disable",
            "--owner",
            &owner_text,
            "--schedule",
            &schedule,
            "--generation",
            "2",
        ])
        .await;
    assert_eq!(disabled["enabled"], false);
    assert_eq!(cli.call(&["run-one"]).await["state"], "idle");
    let status = cli
        .call(&["status", "--owner", &owner_text, "--schedule", &schedule])
        .await;
    assert!(status["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|j| j["id"] == pending_id && j["state"] == "interrupted"));

    // A same JSON revision string with a new saved write is still stale.
    assert_eq!(cli.enable(&owner_text, &schedule, 3).await["generation"], 4);
    due(pool, &schedule).await;
    let stale = cli.call(&["tick"]).await;
    flow.name = "Edited after queueing".into();
    db.save_flow_with_user(&flow, owner).await.unwrap();
    let discarded = cli.call(&["run-one"]).await;
    assert_eq!(discarded["id"], stale["job"]["id"]);
    assert_eq!(discarded["state"], "interrupted");

    // Reassigning the stored workflow invalidates a queued job even when
    // its JSON revision and database timestamp have not changed.
    let recipient = Flow::new("recipient fixture").id;
    db.create_user(&UserRecord {
        id: recipient,
        email: "schedule-recipient@example.test".into(),
        username: "schedule-recipient".into(),
        password_hash: "only-a-disposable-fixture".into(),
        roles: vec![],
        created_at: time,
        updated_at: time,
    })
    .await
    .unwrap();
    let transfer_flow = literal_flow();
    db.save_flow_with_user(&transfer_flow, owner).await.unwrap();
    let transfer_schedule = cli.configure(&owner_text, &transfer_flow).await;
    due(pool, &transfer_schedule).await;
    let transfer_job = cli.call(&["tick"]).await;
    sqlx::query("UPDATE flows SET user_id = $2 WHERE id = $1")
        .bind(transfer_flow.id.to_string())
        .bind(recipient.to_string())
        .execute(pool)
        .await
        .unwrap();
    let revoked = cli.call(&["run-one"]).await;
    assert_eq!(revoked["id"], transfer_job["job"]["id"]);
    assert_eq!(revoked["state"], "interrupted");

    // Simulate process loss after an authorized claim and before reporting.
    let crash_flow = literal_flow();
    db.save_flow_with_user(&crash_flow, owner).await.unwrap();
    let crash_schedule = cli.configure(&owner_text, &crash_flow).await;
    due(pool, &crash_schedule).await;
    let crash_enqueue = cli.call(&["tick"]).await;
    let store = PgIntervalSchedules::new(pool.clone());
    let IntervalClaim::Started(claim) = store.start_one().await.unwrap() else {
        panic!("expected an authorized inert claim");
    };
    assert_eq!(claim.id(), crash_enqueue["job"]["id"].as_str().unwrap());
    drop(claim);
    assert_eq!(cli.call(&["run-one"]).await["state"], "idle");
    due(pool, &crash_schedule).await;
    let while_unknown = cli.call(&["tick"]).await;
    assert_eq!(while_unknown["tick"]["result"], "recorded");
    assert_eq!(while_unknown["job"], Value::Null);
    assert!(!store
        .remove_owned(owner, crash_schedule.parse().unwrap(), 2)
        .await
        .unwrap());
    let visible = cli
        .call(&[
            "status",
            "--owner",
            &owner_text,
            "--schedule",
            &crash_schedule,
        ])
        .await;
    assert_eq!(visible["jobs"][0]["state"], "started");
    assert!(visible["jobs"][0]["started_at"].is_string());
    assert!(!visible.to_string().contains("claim_token"));

    #[cfg(unix)]
    verify_explicit_run_loop(&cli, &db, owner, &crash_schedule).await;

    assert_eq!(count(pool, "manual jobs").await, 0);
    assert_eq!(count(pool, "editor executions").await, 0);
}

#[cfg(unix)]
struct RunningLoop {
    child: tokio::process::Child,
    out: tokio::io::BufReader<tokio::process::ChildStdout>,
}

#[cfg(unix)]
async fn stop_loop(RunningLoop { child, mut out }: RunningLoop) -> Vec<Value> {
    use tokio::io::AsyncReadExt;

    let status = Command::new("kill")
        .args(["-TERM", &child.id().unwrap().to_string()])
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let finished =
        tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
    assert!(
        finished.status.success(),
        "{}",
        String::from_utf8_lossy(&finished.stderr)
    );
    let mut output = String::new();
    out.read_to_string(&mut output).await.unwrap();
    output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(unix)]
async fn verify_explicit_run_loop(
    cli: &Cli,
    db: &PgStorage,
    owner: sqlx::types::Uuid,
    crash_schedule: &str,
) {
    async fn until(mut check: impl AsyncFnMut() -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while !check().await {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("scheduler process must reach the expected durable state");
    }

    let pool = db.pool();
    let flow = literal_flow();
    db.save_flow_with_user(&flow, owner).await.unwrap();
    let flow_id = flow.id.to_string();
    let created = cli
        .call(&[
            "create-disabled",
            "--owner",
            &owner.to_string(),
            "--flow",
            &flow_id,
            "--revision",
            &flow.updated_at.to_rfc3339(),
            "--seconds",
            "60",
        ])
        .await;
    let id = created["id"].as_str().unwrap();
    let store = PgIntervalSchedules::new(pool.clone());
    let id_uuid = id.parse().unwrap();
    // Both operator processes are running, but the disabled workflow and a
    // similarly due schedule with an unknown started job cannot start.
    let before_jobs = count(pool, "jobs").await;
    due(pool, crash_schedule).await;
    let before_receipts = count(pool, "receipts").await;
    let (a, b) = tokio::join!(cli.run_loop(), cli.run_loop());
    until(async || count(pool, "receipts").await == before_receipts + 1).await;
    assert_eq!(count(pool, "jobs").await, before_jobs);
    assert!(
        !store
            .get_owned(owner, id_uuid)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );

    cli.enable(&owner.to_string(), id, 1).await;
    let persisted_due = due(pool, id).await;
    until(async || {
        let jobs = store.jobs_owned(owner, id_uuid).await.unwrap();
        jobs.len() == 1 && jobs[0].state == "completed"
    })
    .await;
    let (a, b) = tokio::join!(stop_loop(a), stop_loop(b));
    let events: Vec<_> = a.into_iter().chain(b).collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "run")
            .count(),
        1
    );
    assert_eq!(
        cursor(pool, id).await,
        persisted_due + chrono::Duration::seconds(660)
    );
    let recorded_before_restart = count(pool, "receipts").await;

    // Restart the CLI supervisor, simulating downtime since the same nominal
    // grid. Only one new job/receipt can land despite ten missed slots.
    let restart_due = due(pool, id).await;
    let restart = cli.run_loop().await;
    until(async || {
        let jobs = store.jobs_owned(owner, id_uuid).await.unwrap();
        jobs.len() == 2 && jobs.iter().all(|job| job.state == "completed")
    })
    .await;
    let events = stop_loop(restart).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "run")
            .count(),
        1
    );
    assert!(events
        .iter()
        .any(|event| event["event"] == "tick" && event["result"]["skipped_slots"] == 10));
    assert_eq!(
        cursor(pool, id).await,
        restart_due + chrono::Duration::seconds(660)
    );
    assert_eq!(count(pool, "receipts").await, recorded_before_restart + 1);
    assert_eq!(count(pool, "jobs").await, before_jobs + 2);
    let jobs = store
        .jobs_owned(owner, crash_schedule.parse().unwrap())
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, "started");
}
