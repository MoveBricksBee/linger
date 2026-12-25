use std::collections::BTreeMap;

use super::{
    adapter::{self, ClientEvent, DeliveryObservation, DeliveryReceipt, WorkflowAdapter},
    context,
    repository::{Repository, StartReceipt},
    result::{self, OutputStatus, Verdict},
    types::*,
    Result,
};

fn id(prefix: &str) -> String {
    crate::store::gen_id(prefix)
}

fn validate_session_bindings(definition: &WorkflowDefinition, sessions: &BTreeMap<String, String>) -> Result<()> {
    for step in &definition.steps {
        let session = sessions
            .get(&step.id)
            .ok_or_else(|| format!("unresolved_session:{}", step.id))?;
        if !adapter::owns_session(&step.target.engine, session)
            || step
                .target
                .session_id
                .as_ref()
                .is_some_and(|s| s != session)
        {
            return Err(format!("resolved_session_mismatch:{}", step.id));
        }
        if step.role == Role::Review
            && definition
                .steps
                .iter()
                .any(|s| s.role == Role::Execute && sessions.get(&s.id) == Some(session))
        {
            return Err("review_requires_separate_session".into());
        }
    }
    if sessions.len() != definition.steps.len() {
        return Err("unexpected_session_binding".into());
    }
    Ok(())
}

/// The caller resolves/validates client sessions and prepares the development
/// workspace BEFORE this call. No external client is contacted by the core.
#[cfg(test)]
pub fn start(
    repo: &Repository,
    definition: WorkflowDefinition,
    requirement: String,
    task_title: Option<String>,
    sessions: BTreeMap<String, String>,
    run_workspace: Option<String>,
    review_workspace: Option<String>,
    now: i64,
) -> Result<WorkflowRun> {
    start_in_client(repo, definition, requirement, task_title, None, sessions, run_workspace, review_workspace, now, None)
}

pub(super) fn start_in_client(
    repo: &Repository,
    definition: WorkflowDefinition,
    requirement: String,
    task_title: Option<String>,
    list_engine: Option<String>,
    sessions: BTreeMap<String, String>,
    run_workspace: Option<String>,
    review_workspace: Option<String>,
    now: i64,
    receipt: Option<&StartReceipt<'_>>,
) -> Result<WorkflowRun> {
    definition.validate()?;
    if requirement.trim().is_empty() {
        return Err("empty_requirement".into());
    }
    validate_session_bindings(&definition, &sessions)?;
    if definition.steps.iter().any(|s| s.role == Role::Execute)
        && run_workspace.as_ref().map_or(true, |s| s.trim().is_empty())
    {
        return Err("run_workspace_required".into());
    }
    let created_sessions = definition.steps.iter().filter(|step| step.target.session_id.is_none())
        .filter_map(|step| sessions.get(&step.id).cloned()).collect();
    let task_title = Some(resolve_task_title(task_title.as_deref(), &requirement, &definition.name));
    let list_engine = list_engine.filter(|engine| super::adapter::capabilities(engine).is_some())
        .or_else(|| definition.steps.first().map(|step| step.target.engine.clone()));
    let mut run = WorkflowRun {
        id: id("workflow-"),
        revision: 0,
        definition,
        definition_history: vec![],
        status: RunStatus::Running,
        continue_on_restart_receipt: false,
        current_step: 0,
        requirement,
        task_title,
        list_engine,
        user_answers: Vec::new(),
        answer_receipts: BTreeMap::new(),
        run_workspace,
        review_workspace,
        code_snapshot_id: None,
        code_diff: String::new(),
        verification: serde_json::Value::Null,
        sessions,
        created_sessions: Some(created_sessions),
        attempts: Vec::new(),
        artifacts: Vec::new(),
        outputs: BTreeMap::new(),
        last_review: None,
        manual_review: None,
        repair_receipts: BTreeMap::new(),
        review_followup_closed: false,
        reworks: BTreeMap::new(),
        quota_wait: None,
        total_quota_wait_ms: 0,
        step_quota_elapsed_ms: 0,
        quota_auto_resumes: 0,
        quota_exhausted_accounts: Vec::new(),
        quota_account_resets: Default::default(),
        reason: None,
        created_at: now,
        updated_at: now,
    };
    queue(&mut run, now, None)?;
    repo.create_run(run, now, receipt)
}

fn queue(run: &mut WorkflowRun, now: i64, correction: Option<(&str, &str)>) -> Result<()> {
    let step_index = run.current_step;
    let step = &run.definition.steps[step_index];
    let session_id = run
        .sessions
        .get(&step.id)
        .ok_or("unresolved_session")?
        .clone();
    let dispatch_id = id("dispatch-");
    let ordinal = 1 + run
        .attempts
        .iter()
        .filter(|a| a.step_index == step_index)
        .count() as u32;
    let (mut prompt, input_artifacts, mut review_evidence) = if run.manual_review_snapshot_pending() {
        // The worker fills the prompt only after freezing the repaired tree.
        (String::new(), Vec::new(), None)
    } else {
        context::build(run, &dispatch_id)?
    };
    let format_corrections = if let Some((body, error)) = correction {
        review_evidence = run.active_attempt().and_then(|a| a.review_evidence.clone());
        // A formatting follow-up must not run the original code task again.
        let prefix = context::FORMAT_CORRECTION;
        prompt = format!("{prefix} Do not execute commands or modify files. Return the complete previous deliverable with a corrected trailing linger-workflow-result block. Current dispatchId: {}. Error: {}. Previous output as JSON:\n{}\nResult contract:\n{}",
            serde_json::to_string(&dispatch_id).map_err(|e| e.to_string())?, error,
            serde_json::to_string(body).map_err(|e| e.to_string())?,
            prompt.split("Finish with exactly").nth(1).ok_or("result_contract_missing")?);
        1
    } else {
        0
    };
    let correction_snapshot_id = correction
        .and_then(|_| run.artifacts.last())
        .and_then(|a| a.code_snapshot_id.clone());
    context::ensure_size(&prompt)?;
    run.attempts.push(StepAttempt {
        dispatch_id,
        step_index,
        ordinal,
        session_id,
        turn_id: None,
        status: AttemptStatus::Queued,
        outbox: OutboxStatus::Pending,
        prompt_hash: context::hash(&prompt),
        prompt,
        input_artifacts,
        artifact_id: None,
        started_at: None,
        not_before: now,
        busy_since: None,
        busy_count: 0,
        format_corrections,
        correction_snapshot_id,
        repair_source_tree: None,
        antigravity_delivery_id: None,
        review_evidence,
        auto_review_resume: false,
    });
    Ok(())
}

pub const MAX_QUOTA_RESUMES: u32 = 5;
pub const QUOTA_RECHECK_INTERVAL_MS: i64 = 5 * 60_000;
pub const QUOTA_UNKNOWN_RESET_RECHECK_MS: i64 = 60_000;

pub fn next_quota_check_at(reset_at_ms: Option<i64>, now: i64) -> i64 {
    if let Some(reset) = reset_at_ms.filter(|reset| *reset > now) {
        reset.min(now.saturating_add(QUOTA_RECHECK_INTERVAL_MS)).max(now.saturating_add(1_000))
    } else {
        now.saturating_add(QUOTA_UNKNOWN_RESET_RECHECK_MS)
    }
}

fn enter_quota_wait(
    run: &mut WorkflowRun,
    source: QuotaWaitSource,
    reason: String,
    reset_at_ms: Option<i64>,
    now: i64,
) -> bool {
    if run.definition.limits.quota_policy != QuotaPolicy::WaitAndResume
        || run.quota_auto_resumes >= MAX_QUOTA_RESUMES
    {
        return false;
    }
    let Some(step) = run.definition.steps.get(run.current_step) else {
        return false;
    };
    let Some(session_id) = run.sessions.get(&step.id).cloned() else {
        return false;
    };
    if let Some(started) = run.active_attempt().and_then(|a| a.started_at) {
        run.step_quota_elapsed_ms = run.step_quota_elapsed_ms
            .saturating_add(now.saturating_sub(started).max(0));
    }
    // A receipt can race a user pause, including while send() is outside the DB lock.
    if run.status == RunStatus::Paused {
        run.reason = Some("quota_wait_paused".into());
    } else {
        run.status = RunStatus::WaitingQuota;
        run.reason = Some(format!("waiting_quota:{reason}"));
    }
    run.quota_wait = Some(QuotaWait {
        engine: step.target.engine.clone(),
        session_id,
        step_index: run.current_step,
        account_id: None,
        model: step.target.model.clone(),
        source,
        reason,
        reset_at_ms,
        next_check_at_ms: now,
        probe_attempts: 0,
        auto_resumes: run.quota_auto_resumes,
        switched_accounts: run.quota_exhausted_accounts.clone(),
        entered_at_ms: now,
        last_note: None,
    });
    true
}

fn quota_continuation_prefix(role: Role, switched_account: bool) -> &'static str {
    if role == Role::Execute {
        if switched_account {
            "[Quota Recovery Notice] This execution is continuing in a new session on a backup account after the previous account hit its quota limit. Inspect the current workspace and existing uncommitted changes first, preserve valid progress, complete the remaining work, and avoid blindly reverting edits.\n\n"
        } else {
            "[Quota Recovery Notice] The previous attempt for this step was interrupted by client quota exhaustion. Inspect the current workspace and existing uncommitted changes first, preserve valid progress, complete the remaining work, and avoid blindly reverting edits.\n\n"
        }
    } else if role == Role::Review && switched_account {
        "[Quota Recovery Notice] This review is continuing in a new session on a backup account after the previous account hit its quota limit. Read the full supplied evidence for this snapshot before issuing your verdict.\n\n"
    } else {
        "[Quota Recovery Notice] The previous attempt for this step was interrupted by client quota exhaustion. Produce the complete deliverable for this step and finish with the required linger-workflow-result block.\n\n"
    }
}

fn queue_quota_retry(run: &mut WorkflowRun, source: QuotaWaitSource, switched_account: bool, now: i64) -> Result<()> {
    if let Some(previous) = run.active_attempt().filter(|a| a.format_corrections > 0) {
        let original = run.correction_origin(previous).ok_or("correction_snapshot_missing")?;
        let body = run.artifacts.iter().find(|artifact|
            artifact.dispatch_id == original.dispatch_id && Some(&artifact.id) == original.artifact_id.as_ref()
            && artifact.code_snapshot_id == previous.correction_snapshot_id
        ).ok_or("correction_artifact_missing")?.body.clone();
        // Only regenerate the result contract and dispatch ID. A quota retry
        // never authorizes another edit or another verification command.
        return queue(run, now, Some((&body, "Correct the previous result format")));
    }
    queue(run, now, None)?;
    if source == QuotaWaitSource::TurnFailed || switched_account {
        let role = run.definition.steps[run.current_step].role;
        let prefix = quota_continuation_prefix(role, switched_account);
        let attempt = run.attempts.last_mut().ok_or("attempt_missing")?;
        let prompt = format!("{prefix}{}", attempt.prompt);
        context::ensure_size(&prompt)?;
        attempt.prompt_hash = context::hash(&prompt);
        attempt.prompt = prompt;
    }
    Ok(())
}

/// Transactionally claim the intent before contacting the transport. Duplicate
/// ticks cannot both send. The adapter call happens after the DB lock is freed.
pub fn dispatch(
    repo: &Repository,
    run_id: &str,
    revision: u64,
    adapter: &impl WorkflowAdapter,
    now: i64,
) -> Result<WorkflowRun> {
    let claimed = repo.update(run_id, revision, "dispatch_claimed", now, |run| {
        if run.status != RunStatus::Running {
            return Ok(false);
        }
        if run.manual_review_snapshot_pending() {
            return Err("workflow_manual_review_snapshot_pending".into());
        }
        if run.remaining_ms(None, now) == Some(0) {
            run.status = RunStatus::NeedsInput;
            run.reason = Some("run_timeout".into());
            return Ok(true);
        }
        if run.remaining_ms(Some(now), now) == Some(0) {
            run.status = RunStatus::NeedsInput;
            run.reason = Some("workflow_timeout".into());
            return Ok(true);
        }
        let attempt = run.attempts.last_mut().ok_or("attempt_missing")?;
        if attempt.outbox != OutboxStatus::Pending
            || attempt.status != AttemptStatus::Queued
            || now < attempt.not_before
        {
            return Ok(false);
        }
        if context::hash(&attempt.prompt) != attempt.prompt_hash {
            return Err("prompt_hash_mismatch".into());
        }
        attempt.outbox = OutboxStatus::Dispatching;
        attempt.status = AttemptStatus::Dispatching;
        attempt.started_at = Some(now);
        Ok(true)
    })?;
    if claimed.revision == revision || claimed.status != RunStatus::Running {
        return Ok(claimed);
    }
    let attempt = claimed.active_attempt().ok_or("attempt_missing")?;
    let receipt = adapter.send(attempt);
    record_receipt(repo, run_id, &attempt.dispatch_id, receipt, now)
}

/// A pause/stop may race with send(). Merge the receipt into the current
/// revision so an accepted external side effect is never lost to a stale CAS.
pub fn record_receipt(
    repo: &Repository,
    run_id: &str,
    dispatch_id: &str,
    receipt: DeliveryReceipt,
    now: i64,
) -> Result<WorkflowRun> {
    merge(repo, run_id, "delivery_recorded", now, |run| {
        let stopping = run.status == RunStatus::Stopping;
        let Some(attempt) = run
            .attempts
            .last_mut()
            .filter(|a| a.dispatch_id == dispatch_id)
        else {
            return Ok(false);
        };
        if !matches!(
            attempt.outbox,
            OutboxStatus::Dispatching | OutboxStatus::Unknown
        ) {
            return Ok(false);
        }
        if !matches!(
            attempt.status,
            AttemptStatus::Dispatching | AttemptStatus::CancelRequested
        ) {
            return Ok(false);
        }
        match &receipt {
            DeliveryReceipt::Busy => {
                attempt.started_at = None;
                if stopping {
                    attempt.status = AttemptStatus::Cancelled;
                    attempt.outbox = OutboxStatus::Cancelled;
                    run.status = RunStatus::Stopped;
                } else {
                    attempt.status = AttemptStatus::Queued;
                    attempt.outbox = OutboxStatus::Pending;
                    let since = *attempt.busy_since.get_or_insert(now);
                    if now - since >= 60_000 {
                        run.status = RunStatus::NeedsInput;
                        run.reason = Some("client_busy_timeout".into());
                    }
                    let delays = [2_000, 4_000, 8_000, 15_000];
                    attempt.not_before = now + delays[(attempt.busy_count as usize).min(3)];
                    attempt.busy_count = attempt.busy_count.saturating_add(1);
                }
            }
            DeliveryReceipt::Accepted { turn_id } if !turn_id.is_empty() => {
                attempt.turn_id = Some(turn_id.clone());
                attempt.outbox = OutboxStatus::Accepted;
                attempt.status = if stopping {
                    AttemptStatus::CancelRequested
                } else {
                    AttemptStatus::Running
                };
            }
            DeliveryReceipt::Rejected { reason } => {
                attempt.outbox = OutboxStatus::Rejected;
                attempt.status = if stopping {
                    AttemptStatus::Cancelled
                } else {
                    AttemptStatus::Failed
                };
                run.status = if stopping {
                    RunStatus::Stopped
                } else {
                    RunStatus::NeedsInput
                };
                run.reason = Some(reason.clone());
            }
            DeliveryReceipt::QuotaRejected { reason, reset_at_ms } => {
                attempt.outbox = OutboxStatus::Rejected;
                attempt.status = if stopping {
                    AttemptStatus::Cancelled
                } else {
                    AttemptStatus::Failed
                };
                if stopping {
                    run.status = RunStatus::Stopped;
                    run.reason = Some(reason.clone());
                } else if !enter_quota_wait(run, QuotaWaitSource::PreSendRejected, reason.clone(), *reset_at_ms, now) {
                    run.status = RunStatus::NeedsInput;
                    run.reason = Some(if run.quota_auto_resumes >= MAX_QUOTA_RESUMES {
                        format!("quota_resume_limit_reached:{reason}")
                    } else {
                        reason.clone()
                    });
                }
            }
            other => {
                attempt.outbox = OutboxStatus::Unknown;
                if !stopping {
                    run.status = RunStatus::NeedsReconcile;
                }
                run.reason = Some(match other {
                    DeliveryReceipt::Unknown { reason } => reason.clone(),
                    _ => "empty_accepted_turn_id".into(),
                });
            }
        }
        Ok(true)
    })
}

fn merge(
    repo: &Repository,
    run_id: &str,
    kind: &str,
    now: i64,
    mut change: impl FnMut(&mut WorkflowRun) -> Result<bool>,
) -> Result<WorkflowRun> {
    for _ in 0..16 {
        let run = repo.run(run_id)?;
        match repo.update(run_id, run.revision, kind, now, |run| change(run)) {
            Err(error) if error == "workflow_revision_conflict" => continue,
            result => return result,
        }
    }
    Err("workflow_revision_conflict".into())
}

pub fn observe(
    repo: &Repository,
    run_id: &str,
    event: &ClientEvent,
    now: i64,
) -> Result<WorkflowRun> {
    use super::adapter::EvidenceKind;
    if !event.kind.completion_candidate()
        && !matches!(
            event.kind,
            EvidenceKind::TransportFailed
                | EvidenceKind::Disconnected
                | EvidenceKind::UserIntervention
                | EvidenceKind::PermissionRequired
        )
    {
        return repo.run(run_id);
    }
    // A formatting correction shares the original dispatch's evidence and
    // checkpoint. The current dispatch is checked again inside the update.
    let evidence_progress = if event.kind.completion_candidate() || event.page_interrupted() {
        let observed = repo.run(run_id)?;
        observed.active_attempt()
            .filter(|attempt| attempt.dispatch_id == event.dispatch_id)
            .and_then(|attempt| attempt.review_evidence.as_ref())
            .filter(|evidence| evidence.mode != ReviewEvidenceMode::SnapshotFiles)
            .map(|evidence| {
                repo.confirmed_review_offset(evidence).map(|offset| {
                    (offset, evidence.bytes, evidence.mode == ReviewEvidenceMode::Checkpointed && evidence.kind == ReviewEvidenceKind::CodeDiff)
                })
            })
            .transpose()?
    } else {
        None
    };
    let with_checkpoint = |summary: String| {
        match evidence_progress {
            Some((offset, total, true)) if offset < total => {
                format!("{summary}\n已确认读取 {offset} / {total} 字节。同一评审会话重试时可从该位置继续。")
            }
            _ => summary,
        }
    };
    let confirmed = evidence_progress.map(|(offset, _, _)| offset);
    merge(repo, run_id, "client_result", now, |run| {
        if run.status.terminal() {
            return Ok(false);
        }
        let Some(active) = run.attempts.last() else {
            return Ok(false);
        };
        if active.dispatch_id != event.dispatch_id
            || active.session_id != event.session_id
            || event.turn_id.is_empty()
            || active
                .turn_id
                .as_ref()
                .is_some_and(|turn| turn != &event.turn_id)
            || !matches!(
                active.status,
                AttemptStatus::Dispatching
                    | AttemptStatus::Running
                    | AttemptStatus::CancelRequested
            )
        {
            return Ok(false);
        }
        if event.kind == EvidenceKind::Disconnected {
            if run.status != RunStatus::Stopping {
                run.status = RunStatus::NeedsReconcile;
            }
            run.reason = Some("client_disconnected_requires_reconciliation".into());
            return Ok(true);
        }
        if matches!(
            event.kind,
            EvidenceKind::UserIntervention | EvidenceKind::PermissionRequired
        ) {
            if run.status == RunStatus::Stopping {
                return Ok(false);
            }
            run.status = RunStatus::Paused;
            run.reason = Some(
                if event.kind == EvidenceKind::UserIntervention {
                    "client_user_intervention"
                } else {
                    "client_permission_required"
                }
                .into(),
            );
            return Ok(true);
        }
        if run.status == RunStatus::Stopping {
            let active = run.attempts.last_mut().unwrap();
            active.turn_id = Some(event.turn_id.clone());
            active.status = AttemptStatus::Cancelled;
            active.outbox = OutboxStatus::Cancelled;
            run.status = RunStatus::Stopped;
            return Ok(true);
        }
        if run.status == RunStatus::NeedsReconcile
            && (event.kind.completion_candidate() || event.page_interrupted())
        {
            run.status = status_after_reconciled_receipt(run);
        }
        if event.kind == EvidenceKind::TransportFailed {
            let active = run.attempts.last_mut().unwrap();
            active.turn_id = Some(event.turn_id.clone());
            active.outbox = OutboxStatus::Accepted;
            active.status = AttemptStatus::Failed;
            let summary = format!("client_turn_failed:{}", event.body);
            if event.page_interrupted() {
                finish_paging_interruption(run, event, confirmed, with_checkpoint(summary), now);
            } else if let Some(adapter::DeliveryFailure::QuotaExhausted { reason, reset_at_ms, account_id }) = &event.failure {
                if enter_quota_wait(run, QuotaWaitSource::TurnFailed, reason.clone(), *reset_at_ms, now) {
                    if let Some(wait) = &mut run.quota_wait {
                        wait.account_id = account_id.clone();
                    }
                } else {
                    run.status = RunStatus::NeedsInput;
                    run.reason = Some(if run.quota_auto_resumes >= MAX_QUOTA_RESUMES {
                        format!("quota_resume_limit_reached:{reason}")
                    } else {
                        summary
                    });
                }
            } else {
                run.status = RunStatus::NeedsInput;
                run.reason = Some(summary);
            }
            return Ok(true);
        }
        // A correlated native completion is also evidence of acceptance if it
        // arrives before send() returns. A later receipt becomes a no-op.
        let role = run.definition.steps[run.current_step].role;
        let step_id = run.definition.steps[run.current_step].id.clone();
        let snapshot = event.code_snapshot_id.clone().or_else(|| {
            run.attempts
                .last()
                .and_then(|a| a.correction_snapshot_id.clone())
        });
        let parsed = result::parse(&event.body, &event.dispatch_id, role);
        let artifact = Artifact {
            id: id("artifact-"),
            step_id: step_id.clone(),
            dispatch_id: event.dispatch_id.clone(),
            body: event.body.clone(),
            sha256: context::hash(&event.body),
            code_snapshot_id: snapshot.clone(),
        };
        let active = run.attempts.last_mut().unwrap();
        active.turn_id = Some(event.turn_id.clone());
        active.outbox = OutboxStatus::Accepted;
        active.artifact_id = Some(artifact.id.clone());
        let corrections = active.format_corrections;
        let artifact_id = artifact.id.clone();
        run.artifacts.push(artifact);
        let result = match parsed {
            Ok(result) => result,
            Err(error) => {
                run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
                if corrections == 0 {
                    if queue(run, now, Some((&event.body, &error))).is_ok() {
                        // A user pause still prevents dispatch of this follow-up.
                        if run.status != RunStatus::Paused {
                            run.status = RunStatus::Running;
                        }
                        run.reason = Some("correcting_result_format".into());
                        return Ok(true);
                    }
                }
                run.status = RunStatus::NeedsInput;
                run.reason = Some(format!("result_format_requires_input:{error}"));
                return Ok(true);
            }
        };
        match result.status {
            OutputStatus::NeedsInput => {
                run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
                run.status = RunStatus::NeedsInput;
                run.reason = Some(with_checkpoint(result.summary));
                return Ok(true);
            }
            OutputStatus::Failed => {
                run.attempts.last_mut().unwrap().status = AttemptStatus::Failed;
                run.status = RunStatus::NeedsInput;
                run.reason = Some(with_checkpoint(result.summary));
                return Ok(true);
            }
            OutputStatus::RetryEvidence => {
                run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
                finish_paging_interruption(run, event, confirmed, with_checkpoint(result.summary), now);
                return Ok(true);
            }
            OutputStatus::Completed => {}
        }
        if role == Role::Execute && snapshot.as_ref().map_or(true, |s| s.is_empty()) {
            run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
            run.status = RunStatus::NeedsInput;
            run.reason = Some("execution_snapshot_missing".into());
            return Ok(true);
        }
        if role == Role::Execute {
            // Do not overwrite accepted code evidence with an unsuccessful attempt.
            if run.code_snapshot_id != snapshot {
                run.code_diff.clear();
                run.verification = serde_json::Value::Null;
            }
            run.code_snapshot_id = snapshot.clone();
            if let Some(diff) = &event.code_diff {
                run.code_diff = diff.clone();
            }
            if let Some(checks) = &event.verification {
                run.verification = checks.clone();
            }
        }
        if role == Role::Review
            && run.definition.steps.iter().any(|s| s.role == Role::Execute)
            && (run.code_snapshot_id.is_none() || run.code_snapshot_id != snapshot)
        {
            run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
            run.status = RunStatus::NeedsInput;
            run.reason = Some("review_snapshot_stale".into());
            return Ok(true);
        }
        if evidence_progress.is_some_and(|(offset, total, _)| offset != total)
            && result.review.as_ref().is_some_and(|r| r.effective_verdict() == Verdict::Passed)
        {
            run.attempts.last_mut().unwrap().status = AttemptStatus::NeedsInput;
            finish_paging_interruption(run, event, confirmed, with_checkpoint("评审证据未读完，请重试当前评审。".into()), now);
            return Ok(true);
        }
        run.attempts.last_mut().unwrap().status = AttemptStatus::Succeeded;
        run.clear_step_quota_state();
        run.outputs.insert(step_id.clone(), artifact_id.clone());
        run.reason = None;
        let chat_review = run.manual_review.as_ref().and_then(|review| review.repair.as_ref())
            .filter(|_| role == Role::Execute).map(|repair| repair.review_step);
        let confirm = chat_review.is_none() && run.definition.steps[run.current_step].confirm_after;
        if let Some(review) = result.review {
            run.last_review = Some(artifact_id);
            let verdict = review.effective_verdict();
            if run.manual_review.is_some() {
                run.status = RunStatus::Stopped;
                run.reason = Some(match verdict {
                    Verdict::Passed => "manual_review_passed",
                    Verdict::ChangesRequested => "manual_review_changes_requested",
                    Verdict::Blocked => "manual_review_blocked",
                }.into());
                return Ok(true);
            }
            match verdict {
                Verdict::Blocked => {
                    run.status = RunStatus::NeedsInput;
                    run.reason = Some(with_checkpoint(result.summary));
                    return Ok(true);
                }
                Verdict::ChangesRequested => {
                    match repair_step_index(run, run.definition.steps[run.current_step].repair_target.as_deref()) {
                        Ok(index) => rewind_for_repair(run, index),
                        Err(reason) => {
                            run.status = RunStatus::NeedsInput;
                            run.reason = Some(reason);
                            return Ok(true);
                        }
                    }
                }
                Verdict::Passed => {
                    run.current_step += 1;
                }
            }
        } else if let Some(review_step) = chat_review {
            run.current_step = review_step;
        } else {
            run.current_step += 1;
        }
        if confirm {
            run.status = RunStatus::Paused;
        }
        if run.current_step == run.definition.steps.len() {
            if run.status != RunStatus::Paused {
                run.status = RunStatus::Succeeded;
            }
        } else if let Err(error) = queue(run, now, None) {
            run.status = RunStatus::NeedsInput;
            run.reason = Some(error);
        }
        Ok(true)
    })
}

fn finish_paging_interruption(
    run: &mut WorkflowRun,
    event: &ClientEvent,
    confirmed: Option<usize>,
    summary: String,
    now: i64,
) {
    let reason = match queue_review_resume(run, event, confirmed, now) {
        Ok(true) => return,
        Ok(false) => summary,
        Err(detail) => format!("{summary}\n{detail}"),
    };
    run.status = RunStatus::NeedsInput;
    run.reason = Some(reason);
}

fn queue_review_resume(
    run: &mut WorkflowRun,
    event: &ClientEvent,
    confirmed: Option<usize>,
    now: i64,
) -> Result<bool> {
    use adapter::EvidenceKind;
    const BACKOFF_MS: [i64; 2] = [2_000, 4_000];
    let (Some(confirmed), Some(attempt)) = (confirmed, run.active_attempt()) else {
        return Ok(false);
    };
    let step = &run.definition.steps[run.current_step];
    if run.status != RunStatus::Running
        || !(event.kind == EvidenceKind::NativeTurnSettled || event.page_interrupted())
        || run.code_snapshot_id.is_none()
        || run.code_snapshot_id != event.code_snapshot_id
        || step.role != Role::Review
        || step.target.engine != "chatgpt"
        || step.target.transport.as_deref() != Some("silent")
        || attempt.step_index != run.current_step
        || run.sessions.get(&step.id) != Some(&attempt.session_id)
        || attempt.outbox != OutboxStatus::Accepted
        || run.verification["status"] == "failed"
    {
        return Ok(false);
    }
    let Some(evidence) = attempt.review_evidence.as_ref()
        .filter(|evidence| evidence.mode == ReviewEvidenceMode::Checkpointed && confirmed < evidence.bytes)
        .cloned()
    else {
        return Ok(false);
    };
    let used = run.attempts.iter().filter(|attempt| {
        attempt.auto_review_resume && attempt.review_evidence.as_ref() == Some(&evidence)
    }).count();
    let Some(delay) = BACKOFF_MS.get(used).copied() else {
        return Err(format!("已用完 {used} 次自动续审，请核对分页记录后重试当前 Review。"));
    };
    if run.remaining_ms(attempt.started_at, now)
        .is_some_and(|remaining| remaining <= delay as u64)
    {
        return Err("运行或步骤的剩余时限不足，无法安排自动续审。".into());
    }
    queue(run, now, None)?;
    let next = run.attempts.last_mut().unwrap();
    if next.review_evidence.as_ref() != Some(&evidence) || next.session_id != event.session_id {
        run.attempts.pop();
        return Err("续审证据或会话与原交接不一致，请核对后重试。".into());
    }
    next.auto_review_resume = true;
    next.not_before = now.saturating_add(delay);
    run.reason = Some(format!(
        "评审分页中断，已安排第 {} / {} 次自动续审。已确认读取 {confirmed} / {} 字节。",
        used + 1, BACKOFF_MS.len(), evidence.bytes,
    ));
    Ok(true)
}

fn repair_step_index(run: &WorkflowRun, target: Option<&str>) -> Result<usize> {
    let review = &run.definition.steps[run.current_step];
    let target = target.ok_or("review_has_no_repair_target")?;
    let index = run.definition.steps[..run.current_step].iter()
        .position(|step| step.id == target && step.role == Role::Execute).ok_or("invalid_repair_target")?;
    if !run.outputs.contains_key(target) { return Err("repair_target_output_missing".into()); }
    let used = run.reworks.get(&review.id).copied().unwrap_or(0);
    let limit = review.max_reworks.unwrap_or(run.definition.limits.max_reworks);
    if used >= limit { return Err("rework_limit_reached".into()); }
    Ok(index)
}

fn rewind_for_repair(run: &mut WorkflowRun, index: usize) {
    let review = &run.definition.steps[run.current_step];
    *run.reworks.entry(review.id.clone()).or_default() += 1;
    run.current_step = index;
    run.clear_step_quota_state();
    for step in &run.definition.steps[index..] {
        run.outputs.remove(&step.id);
    }
}

fn accepted_review(run: &WorkflowRun, index: usize) -> Result<(&Artifact, &StepAttempt)> {
    let step = run.definition.steps.get(index)
        .filter(|step| step.role == Role::Review).ok_or("review_artifact_missing")?;
    let artifact = run.artifacts.iter().find(|artifact| {
        Some(&artifact.id) == run.last_review.as_ref() && artifact.step_id == step.id
    }).ok_or("review_artifact_missing")?;
    let attempt = run.attempts.iter().find(|attempt| {
        attempt.step_index == index && attempt.status == AttemptStatus::Succeeded
            && attempt.outbox == OutboxStatus::Accepted && attempt.dispatch_id == artifact.dispatch_id
            && attempt.artifact_id.as_ref() == Some(&artifact.id)
    }).ok_or("review_artifact_missing")?;
    if context::hash(&artifact.body) != artifact.sha256 {
        return Err("review_artifact_hash_mismatch".into());
    }
    if artifact.code_snapshot_id.as_deref().map_or(true, str::is_empty) {
        return Err("review_snapshot_missing".into());
    }
    Ok((artifact, attempt))
}

pub(super) fn manual_review_sessions(
    run: &WorkflowRun, action: ManualReviewAction<'_>, resolve: impl Fn(&str) -> Result<String>,
) -> Result<ManualReviewSessions> {
    if run.status != RunStatus::Stopped || run.has_in_flight() || run.review_followup_closed
        || (run.manual_review.is_none() && !matches!(run.reason.as_deref(),
            Some("rework_limit_reached" | "review_has_no_repair_target")))
        || run.reason.as_deref() == Some("manual_review_passed")
    {
        return Err("workflow_manual_review_requires_takeover".into());
    }
    let index = run.manual_review_step();
    let (artifact, attempt) = accepted_review(run, index)?;
    // accepted_review verifies the historical artifact and its writer. A later
    // reviewed binding may have changed while the new review was still pending.
    let expected = run.manual_review.as_ref().and_then(|r| r.reviewer_session.as_deref())
        .unwrap_or(&attempt.session_id);
    let reviewer = resolve(expected)?;
    let step = &run.definition.steps[index];
    let bound = run.sessions.get(&step.id).ok_or("unresolved_session")?;
    if resolve(bound)? != reviewer {
        return Err("workflow_manual_review_session_changed".into());
    }
    let executor = match action {
        ManualReviewAction::Repair(request) => {
            if run.reason.as_deref() == Some("manual_review_blocked") {
                return Err("workflow_review_evidence_required".into());
            }
            let (index, session) = chat_repair_target(run, request, &resolve)?;
            if session == reviewer { return Err("review_requires_separate_session".into()); }
            Some((index, session))
        }
        ManualReviewAction::Evidence(text) => {
            if run.reason.as_deref() != Some("manual_review_blocked") || artifact.code_snapshot_id != run.code_snapshot_id {
                return Err("workflow_not_awaiting_review_evidence".into());
            }
            if text.trim().is_empty() { return Err("empty_answer".into()); }
            None
        }
        ManualReviewAction::Snapshot => None,
    };
    let writers = run.writer_sessions_with_aliases(resolve);
    Ok(ManualReviewSessions { reviewer, executor, writers })
}

fn chat_repair_target(
    run: &WorkflowRun, request: &ChatRepairRequest, resolve: impl Fn(&str) -> Result<String>,
) -> Result<(usize, String)> {
    let index = run.manual_review_step();
    let configured = run.definition.steps.get(index).and_then(|step| step.repair_target.as_ref());
    let target = configured.or(request.target_step.as_ref())
        .ok_or("review_has_no_repair_target")?;
    if request.target_step.as_ref().is_some_and(|id| id != target) {
        return Err("invalid_repair_target".into());
    }
    let execute = run.definition.steps[..index].iter().position(|step| &step.id == target && step.role == Role::Execute)
        .ok_or("invalid_repair_target")?;
    if run.last_review.as_ref() != Some(&request.review_id) { return Err("review_snapshot_stale".into()); }
    if request.instruction.trim().is_empty() { return Err("empty_answer".into()); }
    let accepted = run.attempts.iter().rev().find(|a| a.step_index == execute &&
        a.status == AttemptStatus::Succeeded && a.outbox == OutboxStatus::Accepted)
        .ok_or("repair_target_output_missing")?;
    let bound = run.sessions.get(target).ok_or("unresolved_session")?;
    let session = resolve(bound)?;
    if resolve(&request.session_id)? != session || resolve(&accepted.session_id)? != session {
        return Err("workflow_manual_review_session_changed".into());
    }
    Ok((execute, session))
}

pub(super) fn submit_manual_review(
    repo: &Repository, id: &str, revision: u64, now: i64,
    action: ManualReviewAction<'_>, sessions: ManualReviewSessions,
) -> Result<WorkflowRun> {
    let event = match action {
        ManualReviewAction::Repair(_) => "chat_repair_submitted",
        ManualReviewAction::Evidence(_) => "review_evidence_submitted",
        ManualReviewAction::Snapshot => "manual_review_submitted",
    };
    let ManualReviewSessions { reviewer, executor, writers } = sessions;
    let snapshot_writers = if executor.is_some() { Default::default() } else { writers };
    repo.submit_manual_review(id, revision, now, event, &snapshot_writers, |run| {
        let review_step = run.manual_review_step();
        run.adopt_session(review_step, reviewer.clone());
        // Keep the last repair from hosts that only persisted it on the current review.
        if let Some(prior) = run.manual_review.as_ref().and_then(|review| review.repair.as_ref()) {
            run.repair_receipts.entry(prior.source_revision).or_insert_with(|| prior.clone());
        }
        let repair = if let ManualReviewAction::Repair(request) = action {
            let (execute, session) = executor.ok_or("invalid_repair_target")?;
            if run.definition.steps[review_step].repair_target.is_none() {
                run.definition_history.push(run.definition.clone());
                run.definition.steps[review_step].repair_target = Some(run.definition.steps[execute].id.clone());
            }
            run.adopt_session(execute, session);
            // These outputs describe the old tree. Keep their artifacts in history.
            for step in &run.definition.steps[execute + 1..] { run.outputs.remove(&step.id); }
            run.current_step = execute;
            Some(ManualRepair { review_step, source_revision: revision, source_review: request.review_id.clone(),
                instruction: request.instruction.trim().into(), target_step: request.target_step.clone(),
                session_id: Some(request.session_id.clone()) })
        } else {
            run.current_step = review_step;
            if let ManualReviewAction::Evidence(text) = action {
                run.record_answer(revision, text.to_owned());
            }
            None
        };
        validate_session_bindings(&run.definition, &run.sessions)?;
        run.outputs.remove(&run.definition.steps[run.current_step].id);
        let snapshot_pending = matches!(action, ManualReviewAction::Snapshot);
        if let Some(receipt) = &repair {
            run.repair_receipts.insert(revision, receipt.clone());
        }
        run.clear_step_quota_state();
        run.manual_review = Some(ManualReview {
            submitted_at: now, snapshot_pending, repair,
            reviewer_session: Some(reviewer),
            quota_wait_at_submission_ms: run.total_quota_wait_ms,
        });
        run.status = RunStatus::Running;
        run.reason = snapshot_pending.then(|| "manual_review_preparing".into());
        queue(run, now, None)
    })
}

pub(super) fn finish_review_followup(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "review_followup_closed", now, |run| {
        if run.review_followup_closed { return Ok(false); }
        if !matches!(run.status, RunStatus::NeedsInput | RunStatus::Stopped) || run.has_in_flight()
            || run.reason.as_deref() == Some("manual_review_passed")
            || (run.status == RunStatus::Stopped && run.manual_review.is_none()
                && !matches!(run.reason.as_deref(), Some("rework_limit_reached" | "review_has_no_repair_target"))) {
            return Err("workflow_review_followup_unavailable".into());
        }
        accepted_review(run, run.manual_review_step())?;
        if let Some(attempt) = run.attempts.last_mut().filter(|a| a.outbox == OutboxStatus::Pending) {
            attempt.outbox = OutboxStatus::Cancelled;
            attempt.status = AttemptStatus::Cancelled;
        }
        run.review_followup_closed = true;
        run.status = RunStatus::Stopped;
        Ok(true)
    })
}

pub(super) fn validate_repair_target(run: &WorkflowRun, target: &str, now: i64) -> Result<usize> {
    let step = run.definition.steps.get(run.current_step).ok_or("invalid_current_step")?;
    if run.status != RunStatus::NeedsInput || run.reason.as_deref() != Some("review_has_no_repair_target")
        || step.role != Role::Review || step.repair_target.is_some()
    {
        return Err("workflow_not_awaiting_repair_target".into());
    }
    let attempt = run.active_attempt().ok_or("attempt_missing")?;
    let artifact_id = run.last_review.as_ref().ok_or("review_artifact_missing")?;
    if attempt.step_index != run.current_step || attempt.status != AttemptStatus::Succeeded
        || attempt.outbox != OutboxStatus::Accepted || attempt.turn_id.as_deref().map_or(true, str::is_empty)
        || attempt.artifact_id.as_ref() != Some(artifact_id)
        || run.outputs.get(&step.id) != Some(artifact_id)
    {
        return Err("settled_review_receipt_mismatch".into());
    }
    let artifact = run.artifacts.iter().find(|a| &a.id == artifact_id).ok_or("review_artifact_missing")?;
    if artifact.step_id != step.id || artifact.dispatch_id != attempt.dispatch_id
        || artifact.code_snapshot_id.as_deref().map_or(true, str::is_empty) || artifact.code_snapshot_id != run.code_snapshot_id
    {
        return Err("review_snapshot_stale".into());
    }
    if context::hash(&artifact.body) != artifact.sha256 { return Err("review_artifact_hash_mismatch".into()); }
    let result = result::parse(&artifact.body, &attempt.dispatch_id, Role::Review)?;
    if result.status != OutputStatus::Completed
        || result.review.as_ref().map(|review| review.effective_verdict()) != Some(Verdict::ChangesRequested)
    {
        return Err("review_did_not_request_changes".into());
    }
    if run.remaining_ms(None, now) == Some(0) { return Err("run_timeout".into()); }
    repair_step_index(run, Some(target))
}

pub(super) fn assign_repair_target(
    repo: &Repository,
    id: &str,
    revision: u64,
    target: &str,
    now: i64,
) -> Result<WorkflowRun> {
    repo.update(id, revision, "repair_target_assigned", now, |run| {
        let index = validate_repair_target(run, target, now)?;
        run.definition_history.push(run.definition.clone());
        run.definition.steps[run.current_step].repair_target = Some(target.to_owned());
        rewind_for_repair(run, index);
        queue(run, now, None)?;
        run.status = RunStatus::Running;
        run.reason = None;
        Ok(true)
    })
}

pub(super) fn queue_for_retarget(run: &mut WorkflowRun, now: i64) -> Result<()> {
    let source = run
        .finish_quota_wait(now)
        .map(|wait| wait.source)
        .unwrap_or(QuotaWaitSource::PreSendRejected);
    run.reset_quota_routing();
    queue_quota_retry(run, source, false, now)?;
    run.status = RunStatus::Running;
    run.reason = None;
    Ok(())
}

pub fn pause(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "paused", now, |run| {
        if !matches!(run.status, RunStatus::Running | RunStatus::WaitingQuota) {
            return Err("workflow_not_running".into());
        }
        if let Some(wait) = run.finish_quota_wait(now) {
            run.quota_wait = Some(wait);
            run.reason = Some("quota_wait_paused".into());
        }
        run.status = RunStatus::Paused;
        Ok(true)
    })
}

pub fn resume(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "resumed", now, |run| {
        if run.status != RunStatus::Paused {
            return Err("workflow_not_paused".into());
        }
        if run.remaining_ms(None, now) == Some(0) {
            return Err("run_timeout".into());
        }
        if run.current_step == run.definition.steps.len() {
            run.status = RunStatus::Succeeded;
        } else if !run.has_in_flight()
            && run.reason.as_deref() == Some("quota_wait_paused")
            && run.active_attempt().is_some_and(|a| a.status == AttemptStatus::Failed)
        {
            if let Some(wait) = run.quota_wait.as_mut() {
                wait.entered_at_ms = now;
                wait.next_check_at_ms = now;
                run.status = RunStatus::WaitingQuota;
                run.reason = Some(format!("waiting_quota:{}", wait.reason));
                return Ok(true);
            }
            // Legacy paused records did not retain a wait object.
            let source = if run.active_attempt().is_some_and(|a| a.outbox == OutboxStatus::Rejected) {
                QuotaWaitSource::PreSendRejected
            } else {
                QuotaWaitSource::TurnFailed
            };
            if !enter_quota_wait(run, source, "resumed_quota_check".into(), None, now) {
                run.clear_step_quota_state();
                queue_quota_retry(run, source, false, now)?;
                run.status = RunStatus::Running;
                run.reason = None;
            }
        } else {
            if run.reason.as_deref() == Some("delivery_confirmed_not_sent") {
                run.reason = None;
            }
            run.status = RunStatus::Running;
        }
        Ok(true)
    })
}

pub fn update_quota_wait(
    repo: &Repository,
    id: &str,
    revision: u64,
    now: i64,
    change: impl FnOnce(&mut WorkflowRun, &mut QuotaWait) -> Result<bool>,
) -> Result<WorkflowRun> {
    repo.update(id, revision, "quota_probe_updated", now, |run| {
        if run.status != RunStatus::WaitingQuota {
            return Ok(false);
        }
        let Some(mut wait) = run.quota_wait.take() else {
            return Ok(false);
        };
        let changed = change(run, &mut wait)?;
        run.quota_wait = Some(wait);
        Ok(changed)
    })
}

pub fn quota_wait_to_needs_input(
    repo: &Repository,
    id: &str,
    revision: u64,
    reason: String,
    now: i64,
) -> Result<WorkflowRun> {
    repo.update(id, revision, "quota_wait_exhausted", now, |run| {
        if run.status != RunStatus::WaitingQuota {
            return Ok(false);
        }
        run.finish_quota_wait(now);
        run.status = RunStatus::NeedsInput;
        run.reason = Some(reason);
        Ok(true)
    })
}

pub fn resume_from_quota(
    repo: &Repository,
    id: &str,
    revision: u64,
    now: i64,
    switched: Option<(String, String, Option<String>)>,
) -> Result<WorkflowRun> {
    resume_with_window(repo, id, revision, now, switched, None)
}

pub(super) fn resume_with_window(
    repo: &Repository, id: &str, revision: u64, now: i64,
    switched: Option<(String, String, Option<String>)>, source_reset_ms: Option<i64>,
) -> Result<WorkflowRun> {
    let kind = if switched.is_some() { "quota_account_switched" } else { "quota_resumed" };
    repo.update(id, revision, kind, now, |run| {
        if run.status != RunStatus::WaitingQuota || run.has_in_flight() {
            return Err("workflow_not_waiting_quota".into());
        }
        let wait = run.finish_quota_wait(now).ok_or("workflow_not_waiting_quota")?;
        if run.remaining_ms(None, now) == Some(0) {
            run.status = RunStatus::NeedsInput;
            run.reason = Some("run_timeout".into());
            return Ok(true);
        }
        run.quota_auto_resumes = run.quota_auto_resumes.saturating_add(1);
        let switched_account = switched.is_some();
        let switch_note = if let Some((session_id, label, exhausted_id)) = switched {
            if let Some(old_id) = exhausted_id {
                let reset = source_reset_ms.or(wait.reset_at_ms)
                    .unwrap_or_else(|| now.saturating_add(QUOTA_UNKNOWN_RESET_RECHECK_MS));
                run.quota_account_resets.insert(old_id.clone(), reset);
                if !run.quota_exhausted_accounts.contains(&old_id) {
                    run.quota_exhausted_accounts.push(old_id);
                }
            }
            let step = &run.definition.steps[run.current_step];
            let conflict = run.definition.steps.iter().any(|other| {
                matches!((step.role, other.role), (Role::Execute, Role::Review) | (Role::Review, Role::Execute))
                    && run.sessions.get(&other.id) == Some(&session_id)
            });
            if conflict {
                return Err("review_requires_separate_session".into());
            }
            if step.role == Role::Review {
                if let Some(review) = &mut run.manual_review {
                    review.reviewer_session = Some(session_id.clone());
                }
            }
            run.definition_history.push(run.definition.clone());
            run.adopt_session(run.current_step, session_id);
            validate_session_bindings(&run.definition, &run.sessions)?;
            Some(format!("quota_switched_account:{label}"))
        } else {
            None
        };
        queue_quota_retry(run, wait.source, switched_account, now)?;
        run.status = RunStatus::Running;
        run.reason = switch_note;
        Ok(true)
    })
}

pub fn retry_quota_now(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "quota_retry_requested", now, |run| {
        if run.status != RunStatus::WaitingQuota || run.has_in_flight() {
            return Err("workflow_not_waiting_quota".into());
        }
        let wait = run.finish_quota_wait(now).ok_or("workflow_not_waiting_quota")?;
        if run.remaining_ms(None, now) == Some(0) {
            return Err("run_timeout".into());
        }
        run.reset_quota_routing();
        queue_quota_retry(run, wait.source, false, now)?;
        run.status = RunStatus::Running;
        run.reason = None;
        Ok(true)
    })
}

pub fn answer(
    repo: &Repository,
    id: &str,
    revision: u64,
    text: String,
    now: i64,
) -> Result<WorkflowRun> {
    answer_review_question(repo, id, revision, revision, text, now, None)
}

pub(super) fn answer_review_question(
    repo: &Repository, id: &str, revision: u64, source_revision: u64, text: String,
    now: i64, session: Option<String>,
) -> Result<WorkflowRun> {
    let updated = repo.update(id, revision, "user_answer", now, |run| {
        if run.status != RunStatus::NeedsInput || run.has_in_flight() {
            return Err("workflow_not_awaiting_input".into());
        }
        if text.trim().is_empty() {
            return Err("empty_answer".into());
        }
        if run.remaining_ms(None, now) == Some(0) {
            return Err("run_timeout".into());
        }
        if let Some(session) = session {
            run.adopt_session(run.current_step, session);
            validate_session_bindings(&run.definition, &run.sessions)?;
        }
        run.clear_step_quota_state();
        run.record_answer(source_revision, text.clone());
        if let Some(attempt) = run.attempts.last_mut() {
            if attempt.outbox == OutboxStatus::Pending {
                attempt.outbox = OutboxStatus::Cancelled;
                attempt.status = AttemptStatus::Cancelled;
            }
        }
        if run.current_step >= run.definition.steps.len() {
            return Err("no_step_to_retry".into());
        }
        queue(run, now, None)?;
        run.status = RunStatus::Running;
        run.reason = None;
        Ok(true)
    });
    if let Err(error) = &updated {
        if error == "workflow_revision_conflict" {
            let run = repo.run(id)?;
            if run.received_answer(source_revision, &text) { return Ok(run); }
        }
    }
    updated
}

pub fn stop(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "stop_requested", now, |run| {
        if run.status.terminal() {
            return Ok(false);
        }
        if run.finish_quota_wait(now).is_some()
            || run.reason.as_deref().is_some_and(|r| r.starts_with("waiting_quota:") || r == "quota_wait_paused")
        {
            run.reason = None;
        }
        if run.has_in_flight() {
            run.status = RunStatus::Stopping;
            run.attempts.last_mut().unwrap().status = AttemptStatus::CancelRequested;
        } else if run.manual_review_snapshot_pending() {
            // The preparation worker can still be running verification commands.
            run.status = RunStatus::Stopping;
        } else {
            if let Some(a) = run.attempts.last_mut() {
                if a.status == AttemptStatus::Queued {
                    a.status = AttemptStatus::Cancelled;
                    a.outbox = OutboxStatus::Cancelled;
                }
            }
            run.status = RunStatus::Stopped;
        }
        Ok(true)
    })
}

pub fn cancel(
    repo: &Repository,
    id: &str,
    adapter: &impl WorkflowAdapter,
    now: i64,
) -> Result<WorkflowRun> {
    let snapshot = repo.run(id)?;
    if snapshot.status != RunStatus::Stopping {
        return Ok(snapshot);
    }
    let attempt = snapshot.active_attempt().ok_or("attempt_missing")?;
    if snapshot.manual_review_snapshot_pending() {
        return repo.update(id, snapshot.revision, "cancellation_confirmed", now, |run| {
            let attempt = run.attempts.last_mut().ok_or("attempt_missing")?;
            attempt.status = AttemptStatus::Cancelled;
            attempt.outbox = OutboxStatus::Cancelled;
            run.status = RunStatus::Stopped;
            if run.reason.as_deref() != Some("workflow_timeout") {
                run.reason = Some("manual_review_cancelled".into());
            }
            Ok(true)
        });
    }
    // A stop cannot acknowledge a turn before its send has completed. Otherwise
    // cancellation could release the lease just before the send actually lands.
    if attempt.outbox != OutboxStatus::Accepted || attempt.turn_id.is_none() {
        return Ok(snapshot);
    }
    if !adapter.cancel(attempt) {
        return Ok(snapshot);
    }
    let dispatch_id = attempt.dispatch_id.clone();
    merge(repo, id, "cancellation_confirmed", now, |run| {
        if run.status != RunStatus::Stopping {
            return Ok(false);
        }
        let active = run.attempts.last_mut().ok_or("attempt_missing")?;
        if active.dispatch_id != dispatch_id {
            return Ok(false);
        }
        active.status = AttemptStatus::Cancelled;
        active.outbox = OutboxStatus::Cancelled;
        run.status = RunStatus::Stopped;
        Ok(true)
    })
}

/// A human attestation cannot overtake an in-progress transport call: the
/// client could still accept that call after the resources were released.
pub fn confirm_stopped(
    repo: &Repository,
    id: &str,
    revision: u64,
    now: i64,
) -> Result<WorkflowRun> {
    repo.update_with_writer_check(id, revision, "user_confirmed_stopped", now, true, |run| {
        if !matches!(run.status, RunStatus::Stopping | RunStatus::NeedsReconcile) {
            return Err("run_not_awaiting_stop_confirmation".into());
        }
        if run.manual_review_snapshot_pending() {
            return Err("workflow_manual_review_preparation_stopping".into());
        }
        if let Some(attempt) = run.attempts.last_mut() {
            if attempt.outbox == OutboxStatus::Dispatching {
                return Err("delivery_still_in_progress".into());
            }
            attempt.status = AttemptStatus::Cancelled;
            attempt.outbox = OutboxStatus::Cancelled;
        }
        run.status = RunStatus::Stopped;
        Ok(true)
    })
}

fn status_after_reconciled_receipt(run: &WorkflowRun) -> RunStatus {
    if run.continue_on_restart_receipt {
        RunStatus::Running
    } else {
        RunStatus::Paused
    }
}

pub fn reconcile(
    repo: &Repository,
    id: &str,
    revision: u64,
    adapter: &impl WorkflowAdapter,
    now: i64,
) -> Result<WorkflowRun> {
    let snapshot = repo.run(id)?;
    if snapshot.revision != revision {
        return Err("workflow_revision_conflict".into());
    }
    if !matches!(
        snapshot.status,
        RunStatus::NeedsReconcile | RunStatus::Stopping
    ) {
        return Err("workflow_not_awaiting_reconciliation".into());
    }
    let attempt = snapshot.active_attempt().ok_or("attempt_missing")?;
    if snapshot.status == RunStatus::Stopping && attempt.outbox == OutboxStatus::Dispatching {
        return Err("delivery_still_in_progress".into());
    }
    let observation = adapter.reconcile(attempt);
    repo.update(id, revision, "reconciled", now, |run| {
        let stopping = run.status == RunStatus::Stopping;
        let after_receipt = status_after_reconciled_receipt(run);
        let reviewing = run.definition.steps.get(run.current_step).is_some_and(|step| step.role == Role::Review);
        let silent_review = reviewing && run.definition.steps.get(run.current_step).is_some_and(|step|
            step.target.engine == "chatgpt" && step.target.transport.as_deref() == Some("silent"));
        let expired = run.remaining_ms(None, now) == Some(0);
        let attempt = run.attempts.last_mut().ok_or("attempt_missing")?;
        match observation {
            DeliveryObservation::LegacyReviewConfigNotSent { dispatch_id }
                if !stopping && silent_review && attempt.step_index == run.current_step
                    && attempt.dispatch_id == dispatch_id && attempt.turn_id.is_none()
                    && attempt.artifact_id.is_none() && attempt.status == AttemptStatus::Dispatching
                    && attempt.outbox == OutboxStatus::Unknown =>
            {
                // A positive pre-send rejection is not an uncertain delivery. Keep
                // the original evidence, prompt and dispatch. A second, modern
                // configuration rejection enters NeedsInput rather than looping.
                attempt.started_at = None;
                attempt.status = AttemptStatus::Queued;
                attempt.outbox = OutboxStatus::Pending;
                attempt.not_before = now;
                run.status = if expired { RunStatus::NeedsInput } else { RunStatus::Running };
                run.reason = expired.then(|| "run_timeout".into());
            }
            DeliveryObservation::ReviewEnded { dispatch_id, outcome }
                if !stopping && reviewing && attempt.step_index == run.current_step
                    && dispatch_id == attempt.dispatch_id && attempt.turn_id.as_ref() == Some(&dispatch_id)
                    && attempt.status == AttemptStatus::Running && attempt.outbox == OutboxStatus::Accepted =>
            {
                attempt.status = AttemptStatus::Failed;
                run.status = RunStatus::NeedsInput;
                run.reason = Some(format!("client_turn_failed:review_{outcome}"));
            }
            DeliveryObservation::NotSent
                if attempt.turn_id.is_none() && attempt.outbox != OutboxStatus::Accepted =>
            {
                attempt.started_at = None;
                attempt.status = if stopping {
                    AttemptStatus::Cancelled
                } else {
                    AttemptStatus::Queued
                };
                attempt.outbox = if stopping {
                    OutboxStatus::Cancelled
                } else {
                    OutboxStatus::Pending
                };
                attempt.not_before = now;
                run.status = if stopping {
                    RunStatus::Stopped
                } else {
                    RunStatus::Paused
                };
                run.reason = Some("delivery_confirmed_not_sent".into());
            }
            DeliveryObservation::Accepted { turn_id }
                if !turn_id.is_empty()
                    && attempt.turn_id.as_ref().map_or(true, |old| old == &turn_id) =>
            {
                attempt.turn_id = Some(turn_id);
                attempt.status = if stopping {
                    AttemptStatus::CancelRequested
                } else {
                    AttemptStatus::Running
                };
                attempt.outbox = OutboxStatus::Accepted;
                run.status = if stopping {
                    RunStatus::Stopping
                } else {
                    after_receipt
                };
                run.reason = Some("delivery_found_observing".into());
            }
            _ => return Ok(false),
        }
        Ok(true)
    })
}

pub fn check_timeout(repo: &Repository, id: &str, revision: u64, now: i64) -> Result<WorkflowRun> {
    repo.update(id, revision, "timeout", now, |run| {
        if run.status.terminal() || matches!(run.status, RunStatus::Stopping | RunStatus::WaitingQuota) {
            return Ok(false);
        }
        let started = run.active_attempt().filter(|_| run.has_in_flight()).and_then(|a| a.started_at);
        let expired = run.remaining_ms(started, now) == Some(0);
        if !expired {
            return Ok(false);
        }
        if run.status == RunStatus::NeedsInput
            && run.reason.as_deref() == Some("workflow_timeout")
            && !run.has_in_flight()
        {
            return Ok(false);
        }
        if run.has_in_flight() {
            run.status = RunStatus::Stopping;
            run.attempts.last_mut().unwrap().status = AttemptStatus::CancelRequested;
        } else if run.manual_review_snapshot_pending() {
            run.status = RunStatus::Stopping;
        } else {
            run.status = RunStatus::NeedsInput;
        }
        run.reason = Some("workflow_timeout".into());
        Ok(true)
    })
}

#[cfg(test)]
mod start_receipt_tests {
    use super::*;

    #[test]
    fn start_request_receipt_replays_after_reopen_without_a_second_outbox_intent() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("workflow.db");
        let definition: WorkflowDefinition = serde_json::from_value(serde_json::json!({
            "schemaVersion":1,"id":"receipt-test","revision":0,"name":"Workflow",
            "steps":[{"id":"text","name":"Text","role":"text","instruction":"Write","target":{"engine":"claude"}}]
        })).unwrap();
        let begin = |repo: &Repository, session: &str, receipt: Option<&StartReceipt<'_>>| {
            start_in_client(
                repo, definition.clone(), "Write a summary".into(), None, None,
                BTreeMap::from([("text".into(), session.into())]), None, None, 100, receipt,
            )
        };
        let first = StartReceipt { request_id: "req-test", fingerprint: "original".into() };
        let original = begin(&Repository::open(&path).unwrap(), "claude-first", Some(&first)).unwrap();
        let repo = Repository::open(&path).unwrap();
        assert_eq!(repo.replay_start(&first).unwrap().unwrap().id, original.id);
        assert_eq!(begin(&repo, "claude-second", Some(&first)).unwrap().id, original.id);
        let conflict = StartReceipt { request_id: "req-test", fingerprint: "different".into() };
        assert_eq!(begin(&repo, "claude-second", Some(&conflict)).err().as_deref(),
            Some("workflow_start_request_conflict"));
        assert_eq!(repo.runs().unwrap().len(), 1);
        assert_eq!(repo.pending_dispatches(100).unwrap().len(), 1);
        assert!(repo.lease_owner("claude-second").unwrap().is_none());
        assert_ne!(begin(&repo, "claude-second", None).unwrap().id, original.id);
        assert_eq!(repo.pending_dispatches(100).unwrap().len(), 2);
    }
}
