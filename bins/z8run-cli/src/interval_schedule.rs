use anyhow::{anyhow, bail, Context};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use z8run_core::{
    engine::{EngineEvent, FlowEngine},
    flow::Flow,
    node::{Node, PortType},
    nodes::function::FunctionNodeFactory,
};
use z8run_storage::{
    interval_schedules::{
        IntervalClaim, IntervalJobOutcome, PgIntervalSchedules, StartedIntervalJob, Tick,
    },
    postgres::PgStorage,
};

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Configure an interval without enabling it
    CreateDisabled {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        flow: String,
        /// Exact updated_at revision from the saved workflow
        #[arg(long)]
        revision: DateTime<Utc>,
        #[arg(long, value_parser = clap::value_parser!(i32).range(60..=86400))]
        seconds: i32,
    },
    /// Configure an exact wrapper and its opted-in literal child, without enabling
    CreateDisabledSubflow {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        flow: String,
        /// Exact updated_at revision from the saved wrapper
        #[arg(long)]
        revision: DateTime<Utc>,
        #[arg(long)]
        child: String,
        /// Exact updated_at revision from the saved, opted-in literal child
        #[arg(long)]
        child_revision: DateTime<Utc>,
        #[arg(long, value_parser = clap::value_parser!(i32).range(60..=86400))]
        seconds: i32,
    },
    /// Explicitly enable an interval
    Enable {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        schedule: String,
        #[arg(long)]
        generation: i64,
    },
    /// Disable an interval and interrupt queued jobs; started work is not retried
    Disable {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        schedule: String,
        #[arg(long)]
        generation: i64,
    },
    /// Show one owned schedule and its 20 newest jobs
    Status {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        schedule: String,
    },
    /// Try to record one due receipt and queue only its inert job
    Tick,
    /// Run at most one queued inert job, without replaying any started job
    RunOne,
    /// Explicitly poll and run this PostgreSQL database's enabled literal schedules
    RunLoop {
        /// Delay between passes (each handles at most one receipt and one job)
        #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(100..=60_000))]
        poll_ms: u64,
    },
}

pub(crate) async fn run(db_url: Option<String>, action: Action) -> anyhow::Result<()> {
    let url = db_url.context("interval scheduling requires a PostgreSQL --db-url or Z8_DB_URL")?;
    if !url.starts_with("postgres://") && !url.starts_with("postgresql://") {
        bail!("interval scheduling requires PostgreSQL");
    }
    // Do not run schema migrations implicitly in an operator job command.
    let db = PgStorage::new(&url).await?;
    let schedules = PgIntervalSchedules::new(db.pool().clone());
    let result = match action {
        Action::CreateDisabled {
            owner,
            flow,
            revision,
            seconds,
        } => {
            let created = schedules
                .create_disabled(
                    owner.parse().context("invalid owner ID")?,
                    flow.parse().context("invalid workflow ID")?,
                    revision,
                    seconds,
                ).await?
                .ok_or_else(|| anyhow!("schedule already exists, workflow was not found, or the exact revision is not an eligible literal"))?;
            json!(created)
        }
        Action::CreateDisabledSubflow {
            owner,
            flow,
            revision,
            child,
            child_revision,
            seconds,
        } => {
            let created = schedules
                .create_disabled_subflow(
                    owner.parse().context("invalid owner ID")?,
                    flow.parse().context("invalid wrapper workflow ID")?,
                    revision,
                    child.parse().context("invalid child workflow ID")?,
                    child_revision,
                    seconds,
                )
                .await?
                .ok_or_else(|| anyhow!("schedule already exists or exact same-owner opted-in wrapper/child revisions are not eligible"))?;
            json!(created)
        }
        Action::Enable {
            owner,
            schedule,
            generation,
        } => set_enabled(&schedules, &owner, &schedule, generation, true).await?,
        Action::Disable {
            owner,
            schedule,
            generation,
        } => set_enabled(&schedules, &owner, &schedule, generation, false).await?,
        Action::Status { owner, schedule } => {
            let owner = owner.parse().context("invalid owner ID")?;
            let id = schedule.parse().context("invalid schedule ID")?;
            let schedule = schedules
                .get_owned(owner, id)
                .await?
                .context("schedule not found")?;
            let jobs = schedules.jobs_owned(owner, id).await?;
            json!({"schedule": schedule, "jobs": jobs})
        }
        Action::Tick => json!(schedules.enqueue_once().await?),
        Action::RunOne => run_one(&schedules).await?,
        Action::RunLoop { poll_ms } => return run_loop(&schedules, poll_ms).await,
    };
    println!("{result}");
    Ok(())
}

async fn run_one(schedules: &PgIntervalSchedules) -> anyhow::Result<Value> {
    Ok(match schedules.start_one().await? {
        IntervalClaim::Idle => json!({"state":"idle"}),
        IntervalClaim::Discarded { id } => json!({"id":id,"state":"interrupted"}),
        IntervalClaim::Started(job) => {
            // One fresh engine per claim: the next claim cannot race this
            // engine's post-terminal bookkeeping. Do not load providers,
            // plugins, Vault, or ordinary workflow configuration.
            let engine = FlowEngine::new();
            engine
                .register_node_type(Arc::new(FunctionNodeFactory))
                .await;
            let outcome = execute_literal(&engine, &job).await;
            if !schedules.finish_started(&job, outcome).await? {
                bail!("scheduled job outcome could not be recorded; it will not be retried");
            }
            json!({"id":job.id(),"state":outcome.as_str()})
        }
    })
}

#[cfg(unix)]
async fn wait_for_stop() -> std::io::Result<()> {
    use tokio::signal::unix::{signal, SignalKind};

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        observed = tokio::signal::ctrl_c() => observed,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn wait_for_stop() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

async fn run_loop(schedules: &PgIntervalSchedules, poll_ms: u64) -> anyhow::Result<()> {
    let mut delay = Duration::ZERO;
    let stop = wait_for_stop();
    tokio::pin!(stop);
    loop {
        // Check signals only between passes. Never drop a claimed job future
        // halfway through this process's attempt to finish its DB outcome.
        tokio::select! {
            biased;
            observed = &mut stop => return observed.context("scheduler stop signal"),
            _ = tokio::time::sleep(delay) => {}
        }

        let polled = schedules.enqueue_once().await?;
        if delay.is_zero() {
            println!("{}", json!({"event":"ready"}));
        }
        if !matches!(polled.tick, Tick::Idle) {
            println!("{}", json!({"event":"tick","result":polled}));
        }
        let run = run_one(schedules).await?;
        if run["state"] != "idle" {
            println!("{}", json!({"event":"run","result":run}));
        }
        delay = Duration::from_millis(poll_ms);
    }
}

async fn set_enabled(
    schedules: &PgIntervalSchedules,
    owner: &str,
    schedule: &str,
    generation: i64,
    enabled: bool,
) -> anyhow::Result<serde_json::Value> {
    let saved = schedules
        .set_enabled(
            owner.parse().context("invalid owner ID")?,
            schedule.parse().context("invalid schedule ID")?,
            generation,
            enabled,
        )
        .await?
        .context("schedule not changed; check ownership, generation, revision and enablement")?;
    Ok(json!(saved))
}

async fn execute_literal(engine: &FlowEngine, job: &StartedIntervalJob) -> IntervalJobOutcome {
    let (Ok(trace), Ok(flow_id)) = (job.id().parse(), job.flow_id().parse()) else {
        return IntervalJobOutcome::Failed;
    };
    let mut flow = Flow::new("Scheduled literal");
    flow.id = flow_id;
    flow.add_node(
        Node::new("Scheduled literal", "function")
            .with_output("output", PortType::Any)
            .with_config(json!({"outputValue":job.literal()})),
    );

    let mut events = engine.subscribe_events();
    if engine.execute_job_if_idle(flow, trace).await.is_err() {
        return IntervalJobOutcome::Failed;
    }
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(EngineEvent::FlowCompleted { trace_id, .. }) if trace_id == trace => {
                    return IntervalJobOutcome::Completed
                }
                Ok(EngineEvent::FlowError { trace_id, .. }) if trace_id == trace => {
                    return IntervalJobOutcome::Failed
                }
                Ok(EngineEvent::FlowStopped { trace_id, .. }) if trace_id == trace => {
                    return IntervalJobOutcome::Interrupted
                }
                Ok(_) => {}
                Err(_) => return IntervalJobOutcome::Interrupted,
            }
        }
    })
    .await
    .unwrap_or(IntervalJobOutcome::Interrupted);
    if matches!(outcome, IntervalJobOutcome::Interrupted) {
        engine.cancel_execution(trace).await;
    }
    outcome
}
