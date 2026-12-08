//! One service tick, with native calls outside SQLite transactions.
//! Model output cannot supply native receipts or quality evidence.
use super::{
    controller as c,
    native_protocol::{self, ResultStatus, Source},
    repository::Repository,
    run_types::*,
    Result,
};
use rusqlite::{Transaction, TransactionBehavior};

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Handoff {
    pub run_id: String,
    pub task_id: String,
    pub dispatch_id: String,
    pub input_manifest_hash: String,
    pub original_requirement: String,
    pub requirements: Vec<Requirement>,
    pub task: PlannedTask,
    pub member: RunMember,
    pub candidate_hash: String,
    pub candidate_path: Option<String>,
    pub dependencies: Vec<(String, String)>,
    pub result_contract: serde_json::Value,
    pub answers: Vec<TaskAnswer>,
    pub feedback: Vec<serde_json::Value>,
}
pub(super) enum Observation {
    Aborted {
        candidate_hash: String,
        summary: String,
    },
    Running,
    Unknown,
    Accepted {
        event_id: String,
        session: String,
        turn: String,
    },
    NotSent {
        event_id: String,
    },
    Final {
        event_id: String,
        session: String,
        turn: String,
        source: Source,
        body: String,
        native_success: bool,
        write_settled: bool,
        candidate_hash: String,
        artifact_ids: Vec<String>,
    },
}
pub(super) trait NativeClient {
    /// Receipts must be owned native facts, never model text or a UI guess.
    fn dispatch(&mut self, handoff: &Handoff) -> c::Receipt;
    fn poll(&mut self, attempt: &Attempt) -> Observation;
    fn cancel(&mut self, ticket: &c::CancelTicket) -> Result<()>;
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Tick {
    Idle,
    Claimed,
    Dispatched,
    Observed,
    CancelRequested,
    AwaitingVerification,
    Blocked,
}
fn transaction<T>(
    repo: &mut Repository,
    action: impl FnOnce(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let tx = repo
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let result = action(&tx)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(result)
}

pub(super) fn tick(
    repo: &mut Repository,
    host: &c::HostToken,
    run_id: &str,
    client: &mut impl NativeClient,
    now: u64,
) -> Result<Tick> {
    let started = std::time::Instant::now();
    let timestamp =
        || now.saturating_add(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
    let run = transaction(repo, |tx| c::watchdog(tx, host, run_id, timestamp()))?;
    let current = run.tasks.iter().find(|t| {
        matches!(
            t.status,
            TaskStatus::Dispatching
                | TaskStatus::Running
                | TaskStatus::Reconciling
                | TaskStatus::Validating
        )
    });
    let Some(task) = current else {
        if run.status == RunStatus::Running {
            return match transaction(repo, |tx| c::claim(tx, host, run_id, timestamp())) {
                Ok(_) => Ok(Tick::Claimed),
                Err(e) if e == "team_serial_resource_busy" => Ok(Tick::Idle),
                Err(e) if e == "team_budget_exhausted" => {
                    transaction(repo, |tx| c::exhausted(tx, host, run_id, timestamp()))?;
                    Ok(Tick::Blocked)
                }
                Err(e)
                    if e == "team_no_ready_task"
                        || e == "team_role_unavailable"
                        || e == "team_budget_exhausted" =>
                {
                    Ok(Tick::Blocked)
                }
                Err(e) => Err(e),
            };
        }
        return Ok(Tick::Idle);
    };
    if task.status == TaskStatus::Validating {
        return Ok(Tick::AwaitingVerification);
    }
    let attempt = task.attempts.last().ok_or("team_attempt_missing")?.clone();
    if attempt.send_status == SendStatus::Pending {
        if run.status != RunStatus::Running {
            return Ok(Tick::Idle);
        }
        let candidate_path = if host.requires_artifact() {
            Some(
                super::candidates::active_path(repo, &run)?
                    .to_string_lossy()
                    .into_owned(),
            )
        } else {
            None
        };
        transaction(repo, |tx| {
            c::begin_send(tx, host, run_id, &attempt.dispatch_id, timestamp())
        })?;
        let member = run
            .members
            .iter()
            .find(|m| m.member.member_id == attempt.member_id)
            .ok_or("team_role_unavailable")?
            .clone();
        let dependencies = task
            .definition
            .depends_on
            .iter()
            .map(|id| {
                let task = run
                    .tasks
                    .iter()
                    .find(|t| t.definition.id == *id)
                    .ok_or("team_invalid_dependency")?;
                Ok((
                    id.clone(),
                    task.output_hash
                        .clone()
                        .ok_or("team_dependency_unverified")?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let contract = serde_json::json!({"format":"one final top-level linger-team-result fenced JSON block","version":1,"taskId":task.definition.id,"dispatchId":attempt.dispatch_id,"inputManifestHash":attempt.input_hash,"allowedStatus":["completed","failed","needs_input"],"requiredFields":["version","taskId","dispatchId","inputManifestHash","status","summary","artifactIds"],"completionMeaning":"proposal awaiting controller verification"});
        let mut feedback = transaction(repo, |tx| {
            run.evidence
                .iter()
                .rev()
                .take(8)
                .map(|id| c::evidence(tx, run_id, id))
                .collect::<Result<Vec<_>>>()
        })?;
        feedback.extend(run.tasks.iter().flat_map(|t|t.attempts.iter().filter_map(|a|a.summary.as_ref().map(|s|serde_json::json!({"taskId":t.definition.id,"dispatchId":a.dispatch_id,"summary":s})))));
        let handoff = Handoff {
            run_id: run_id.into(),
            task_id: task.definition.id.clone(),
            dispatch_id: attempt.dispatch_id.clone(),
            input_manifest_hash: attempt.input_hash.clone(),
            original_requirement: run.plan.original_requirement.clone(),
            requirements: run.plan.requirements.clone(),
            task: c::effective_task(&run, task),
            member,
            candidate_hash: run.candidate_hash.clone(),
            candidate_path,
            dependencies,
            result_contract: contract,
            answers: run.task_answers.clone(),
            feedback,
        };
        let receipt = client.dispatch(&handoff);
        transaction(repo, |tx| {
            c::receipt(
                tx,
                host,
                run_id,
                &attempt.dispatch_id,
                &format!("send-{}", run.attempts_used),
                receipt,
                timestamp(),
            )
        })?;
        return Ok(Tick::Dispatched);
    }
    let observation = client.poll(&attempt);
    match observation {
        Observation::Aborted {
            candidate_hash,
            summary,
        } => {
            transaction(repo, |tx| {
                c::aborted_send(
                    tx,
                    host,
                    run_id,
                    &attempt.dispatch_id,
                    &attempt.input_hash,
                    &candidate_hash,
                    &summary,
                    timestamp(),
                )
            })?;
            Ok(Tick::Observed)
        }
        Observation::Running => {
            if run.status == RunStatus::Stopping {
                if let Some(ticket) = transaction(repo, |tx| {
                    c::reserve_cancel(tx, host, run_id, &attempt.dispatch_id, timestamp())
                })? {
                    let result = client.cancel(&ticket);
                    let error = result.err();
                    transaction(repo, |tx| {
                        c::cancel_result(tx, host, run_id, &ticket, error.as_deref(), timestamp())
                    })?;
                    return Ok(Tick::CancelRequested);
                }
            }
            Ok(Tick::Idle)
        }
        Observation::Unknown => {
            if attempt.send_status == SendStatus::Dispatching {
                transaction(repo, |tx| {
                    c::receipt(
                        tx,
                        host,
                        run_id,
                        &attempt.dispatch_id,
                        &format!("unknown-{}", run.attempts_used),
                        c::Receipt::Unknown,
                        timestamp(),
                    )
                })?;
            } else {
                transaction(repo, |tx| {
                    c::disconnected(tx, host, run_id, &attempt.dispatch_id, timestamp())
                })?;
            }
            Ok(Tick::Idle)
        }
        Observation::Accepted {
            event_id,
            session,
            turn,
        } => {
            if attempt.send_status == SendStatus::Accepted {
                if attempt.native_session_id.as_ref() != Some(&session)
                    || attempt.native_turn_id.as_ref() != Some(&turn)
                {
                    return Err("team_terminal_mismatch".into());
                }
                return Ok(Tick::Idle);
            }
            transaction(repo, |tx| {
                c::receipt(
                    tx,
                    host,
                    run_id,
                    &attempt.dispatch_id,
                    &event_id,
                    c::Receipt::Accepted { session, turn },
                    timestamp(),
                )
            })?;
            Ok(Tick::Observed)
        }
        Observation::NotSent { event_id } => {
            transaction(repo, |tx| {
                c::receipt(
                    tx,
                    host,
                    run_id,
                    &attempt.dispatch_id,
                    &event_id,
                    c::Receipt::NotSent,
                    timestamp(),
                )
            })?;
            Ok(Tick::Observed)
        }
        Observation::Final {
            event_id,
            session,
            turn,
            source,
            body,
            native_success,
            write_settled,
            candidate_hash,
            artifact_ids,
        } => {
            let parsed = native_protocol::parse(
                source,
                &body,
                &task.definition.id,
                &attempt.dispatch_id,
                &attempt.input_hash,
                &artifact_ids,
            );
            let summary = parsed.as_ref().ok().map(|result| result.summary.clone());
            let outcome = if !native_success {
                c::NativeOutcome::Failed
            } else {
                match parsed {
                    Ok(result) => match result.status {
                        ResultStatus::Completed => c::NativeOutcome::Completed,
                        ResultStatus::Failed => c::NativeOutcome::Failed,
                        ResultStatus::NeedsInput => c::NativeOutcome::NeedsInput,
                    },
                    Err(_) => c::NativeOutcome::NeedsInput,
                }
            };
            transaction(repo, |tx| {
                c::terminal(
                    tx,
                    host,
                    run_id,
                    &attempt.dispatch_id,
                    &event_id,
                    c::Terminal {
                        session,
                        turn,
                        input_hash: attempt.input_hash,
                        outcome,
                        write_settled,
                        candidate_hash: Some(candidate_hash),
                        summary,
                    },
                    timestamp(),
                )
            })?;
            Ok(Tick::Observed)
        }
    }
}

/// Owned service loop. Construction requires a non-JSON execution capability.
/// No caller starts this while the production native adapter remains uncertified.
pub(super) fn serve(
    repo: &mut Repository,
    permit: &c::ExecutionPermit,
    owner: &str,
    client: &mut impl NativeClient,
    stop: &std::sync::atomic::AtomicBool,
    clock: impl FnMut() -> u64,
) -> Result<()> {
    serve_with(
        repo,
        permit,
        owner,
        stop,
        clock,
        false,
        |repo, host, id, now| tick(repo, host, id, client, now).map(|_| ()),
    )
}
pub(super) fn serve_with(
    repo: &mut Repository,
    permit: &c::ExecutionPermit,
    owner: &str,
    stop: &std::sync::atomic::AtomicBool,
    mut clock: impl FnMut() -> u64,
    include_completed: bool,
    mut step: impl FnMut(&mut Repository, &c::HostToken, &str, u64) -> Result<()>,
) -> Result<()> {
    use std::sync::atomic::Ordering;
    let mut previous_epoch = 0;
    while !stop.load(Ordering::Acquire) {
        let now = clock();
        if stop.load(Ordering::Acquire) {
            break;
        }
        let host = transaction(repo, |tx| c::acquire(tx, permit, owner, now))?;
        let runs = transaction(repo, |tx| {
            let mut query = tx
                .prepare("SELECT body FROM dev_team_runs WHERE id NOT IN (SELECT run_id FROM dev_team_run_archive) ORDER BY id")
                .map_err(|e| e.to_string())?;
            let mut ids = Vec::new();
            for row in query
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?
            {
                let run: TeamRun = serde_json::from_str(&row.map_err(|e| e.to_string())?)
                    .map_err(|_| "team_invalid_stored_run")?;
                if run.execution_profile_hash.as_deref() == Some(host.profile_hash())
                    && (matches!(
                        run.status,
                        RunStatus::Running
                            | RunStatus::Paused
                            | RunStatus::Stopping
                            | RunStatus::Blocked
                    ) || (include_completed
                        && run.status == RunStatus::Completed
                        && !matches!(run.delivery_status.as_str(), "accepted" | "automated" | "rejected")))
                {
                    ids.push(run.run_id);
                }
            }
            Ok(ids)
        })?;
        for id in runs {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let now = clock();
            let current = transaction(repo, |tx| c::acquire(tx, permit, owner, now))?;
            if current.epoch() != host.epoch() {
                return Err("team_host_stale".into());
            }
            if previous_epoch != host.epoch() {
                transaction(repo, |tx| c::recover(tx, &host, &id, now))?;
            }
            step(repo, &host, &id, now)?;
        }
        previous_epoch = host.epoch();
        if !stop.load(Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    // Service shutdown does not claim its workers have stopped; a new owner reconciles.
    Ok(())
}
