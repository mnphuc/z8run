//! One opt-in job consumer per worker process. A queue lease never licenses an automatic
//! retry: on ambiguous outcomes, interrupt the job and require a new request.

use std::{sync::Weak, time::Duration};

use tokio::time::{self, MissedTickBehavior};
use tracing::warn;
use uuid::Uuid;
use z8run_core::engine::EngineEvent;
use z8run_storage::job_queue::{JobClaim, JobOutcome, JobQueue};

use crate::state::AppState;

pub(crate) fn spawn(state: Weak<AppState>) {
    tokio::spawn(async move {
        let mut ticks = time::interval(Duration::from_millis(300));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let Some(state) = state.upgrade() else { break };
            let Some(queue) = state.job_queue.as_deref() else {
                break;
            };
            if let Err(error) = queue.interrupt_expired().await {
                warn!(%error, "Could not reconcile expired workflow jobs");
                continue;
            }
            match queue.claim().await {
                Ok(Some(claim)) => {
                    let status = run(&state, queue, &claim).await;
                    match queue.finish(&claim, status).await {
                        Ok(true) => {}
                        Ok(false) => {
                            warn!(job = %claim.id, "Workflow job lease lost before completion")
                        }
                        Err(error) => {
                            warn!(%error, job = %claim.id, "Could not record workflow job outcome")
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => warn!(%error, "Could not claim workflow job"),
            }
        }
    });
}

async fn renew(queue: &dyn JobQueue, claim: &JobClaim) -> bool {
    matches!(
        time::timeout(Duration::from_secs(4), queue.renew(claim)).await,
        Ok(Ok(true))
    )
}

async fn run(state: &AppState, queue: &dyn JobQueue, claim: &JobClaim) -> JobOutcome {
    let (Ok(trace), Ok(flow_id), Ok(owner)) = (
        claim.id.parse::<Uuid>(),
        claim.flow_id.parse::<Uuid>(),
        claim.owner_id.parse::<Uuid>(),
    ) else {
        return JobOutcome::Failed;
    };
    let Ok(stored) = state.storage.get_flow_for_user(flow_id, owner).await else {
        return JobOutcome::Failed;
    };
    if stored.updated_at.to_rfc3339() != claim.flow_revision {
        return JobOutcome::Failed;
    }
    let Ok((flow, _)) = crate::subflows::compile_manual(
        &stored,
        owner,
        state.storage.as_ref(),
        state.vault.as_ref(),
    )
    .await
    else {
        return JobOutcome::Failed;
    };
    if flow.nodes.is_empty()
        || crate::google_connect::has_bound_reference(&flow)
        || flow
            .nodes
            .iter()
            .any(|node| crate::routes::is_external_trigger(&node.node_type.0))
    {
        return JobOutcome::Failed;
    }
    // Compilation or storage access could have taken longer than the lease.
    if !renew(queue, claim).await {
        return JobOutcome::Interrupted;
    }
    let mut events = state.engine.subscribe_events();
    if state.engine.execute_job_if_idle(flow, trace).await.is_err() {
        return JobOutcome::Failed;
    }

    let deadline = time::sleep(Duration::from_secs(15 * 60));
    tokio::pin!(deadline);
    let mut heartbeat = time::interval_at(
        time::Instant::now() + Duration::from_secs(8),
        Duration::from_secs(8),
    );
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            _ = heartbeat.tick() => {
                if !renew(queue, claim).await { break; }
            }
            event = events.recv() => match event {
                Ok(EngineEvent::FlowCompleted {trace_id, ..}) if trace_id == trace => return JobOutcome::Completed,
                Ok(EngineEvent::FlowError {trace_id, ..}) if trace_id == trace => return JobOutcome::Failed,
                Ok(EngineEvent::FlowStopped {trace_id, ..}) if trace_id == trace => return JobOutcome::Interrupted,
                Ok(_) => {},
                Err(_) => break,
            }
        }
    }
    state.engine.cancel_execution(trace).await;
    JobOutcome::Interrupted
}
