//! Durable serial controller kernel. No adapter, process launch or model IPC.
//! Native facts and quality evidence have no deserializable public request route.
use super::{
    quality::{self, CheckEvidence, DeliveryEvidence, ReviewEvidence},
    run_types::*,
    types::*,
    Result,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};

fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| "team_revision_limit".into())
}
pub(super) fn get(tx: &Transaction<'_>, id_value: &str) -> Result<TeamRun> {
    id(id_value)?;
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_runs WHERE id=?1",
            [id_value],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_run_missing")?;
    serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_run".into())
}
pub(super) fn list(tx: &Transaction<'_>) -> Result<Value> {
    list_scope(tx, false)
}
pub(super) fn list_archived(tx: &Transaction<'_>) -> Result<Value> {
    list_scope(tx, true)
}
fn list_scope(tx: &Transaction<'_>, archived: bool) -> Result<Value> {
    let mut query = tx
        .prepare("SELECT body FROM dev_team_runs WHERE (id IN (SELECT run_id FROM dev_team_run_archive))=?1 ORDER BY id")
        .map_err(sql)?;
    let rows = query
        .query_map([archived], |r| r.get::<_, String>(0))
        .map_err(sql)?;
    let mut result = Vec::new();
    for row in rows {
        let r: TeamRun =
            serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_invalid_stored_run")?;
        result.push(json!({"runId":r.run_id,"archived":archived,"title":r.plan.original_requirement.lines().next().unwrap_or("项目运行").chars().take(80).collect::<String>(),"revision":r.revision,"status":r.status,"deliveryStatus":r.delivery_status,"teamId":r.plan.team_id,"taskCount":r.tasks.len(),"attemptsUsed":r.attempts_used,"blockedReason":r.blocked_reason}));
    }
    Ok(json!({"runs":result}))
}
pub(super) fn events(tx: &Transaction<'_>, run_id: &str, after: u64) -> Result<Value> {
    get(tx, run_id)?;
    let mut query=tx.prepare("SELECT seq,kind,body FROM dev_team_run_events WHERE run_id=?1 AND seq>?2 ORDER BY seq LIMIT 51").map_err(sql)?;
    let rows = query
        .query_map(params![run_id, integer(after)?], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?;
    let mut events = Vec::new();
    for row in rows {
        let (seq, kind, body) = row.map_err(sql)?;
        let body: Value = serde_json::from_str(&body).map_err(|_| "team_invalid_stored_event")?;
        events.push(json!({"seq":seq,"kind":kind,"body":body}));
    }
    let more = events.len() > 50;
    events.truncate(50);
    let next = if more {
        events.last().and_then(|e| e["seq"].as_u64())
    } else {
        None
    };
    Ok(json!({"events":events,"nextAfterSeq":next}))
}
pub(super) fn evidence(tx: &Transaction<'_>, run_id: &str, evidence_id: &str) -> Result<Value> {
    id(run_id)?;
    id(evidence_id)?;
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_evidence WHERE run_id=?1 AND id=?2",
            params![run_id, evidence_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_evidence_missing")?;
    serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_evidence".into())
}
fn record_evidence(tx: &Transaction<'_>, run: &mut TeamRun, body: Value) -> Result<()> {
    let evidence_id = format!(
        "evidence-{}",
        run.revision.checked_add(1).ok_or("team_revision_limit")?
    );
    let body = encode(&body)?;
    if body.len() > 1024 * 1024 {
        return Err("team_evidence_too_large".into());
    }
    tx.execute(
        "INSERT INTO dev_team_evidence(run_id,id,body) VALUES(?1,?2,?3)",
        params![run.run_id, evidence_id, body],
    )
    .map_err(sql)?;
    run.evidence.push(evidence_id);
    Ok(())
}
pub(super) fn save(
    tx: &Transaction<'_>,
    run: &mut TeamRun,
    kind: &str,
    detail: Value,
) -> Result<()> {
    let previous = run.revision;
    run.revision = previous.checked_add(1).ok_or("team_revision_limit")?;
    let body = encode(run)?;
    if body.len() > 4 * 1024 * 1024 {
        return Err("team_run_too_large".into());
    }
    if previous == 0 {
        tx.execute(
            "INSERT INTO dev_team_runs(id,revision,body) VALUES(?1,?2,?3)",
            params![run.run_id, integer(run.revision)?, body],
        )
        .map_err(sql)?;
    } else if tx
        .execute(
            "UPDATE dev_team_runs SET revision=?2,body=?3 WHERE id=?1 AND revision=?4",
            params![run.run_id, integer(run.revision)?, body, integer(previous)?],
        )
        .map_err(sql)?
        != 1
    {
        return Err("team_revision_conflict".into());
    }
    tx.execute(
        "INSERT INTO dev_team_run_events(run_id,seq,kind,body) VALUES(?1,?2,?3,?4)",
        params![run.run_id, integer(run.revision)?, kind, encode(&detail)?],
    )
    .map_err(sql)?;
    Ok(())
}
pub(super) fn prepare(tx: &Transaction<'_>, plan: &RunPlan, now: u64) -> Result<Value> {
    plan.validate()?;
    let count: i64 = tx
        .query_row("SELECT COUNT(*) FROM dev_team_runs WHERE id NOT IN (SELECT run_id FROM dev_team_run_archive)", [], |r| r.get(0))
        .map_err(sql)?;
    if count >= 100 {
        return Err("team_run_limit".into());
    }
    if tx
        .query_row(
            "SELECT 1 FROM dev_team_runs WHERE id=?1",
            [&plan.run_id],
            |r| r.get::<_, i32>(0),
        )
        .optional()
        .map_err(sql)?
        .is_some()
    {
        return Err("team_run_exists".into());
    }
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_templates WHERE id=?1 AND revision=?2",
            params![plan.team_id, integer(plan.team_revision)?],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_missing")?;
    let team: Team = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
    let head: String = tx
        .query_row(
            "SELECT body FROM dev_team_templates WHERE id=?1 ORDER BY revision DESC LIMIT 1",
            [&plan.team_id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if team.archived
        || serde_json::from_str::<Team>(&head)
            .map_err(|_| "team_invalid_stored_data")?
            .archived
    {
        return Err("team_template_archived".into());
    }
    let mut members = Vec::new();
    for member in &team.members {
        let raw: String = tx
            .query_row(
                "SELECT body FROM dev_team_roles WHERE id=?1 AND revision=?2",
                params![member.role_ref.role_id, integer(member.role_ref.revision)?],
                |r| r.get(0),
            )
            .map_err(sql)?;
        let role: Role = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
        let latest: String = tx
            .query_row(
                "SELECT body FROM dev_team_roles WHERE id=?1 ORDER BY revision DESC LIMIT 1",
                [&role.role_id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if member.accepting_tasks
            && (role.lifecycle != Lifecycle::Active
                || serde_json::from_str::<Role>(&latest)
                    .map_err(|_| "team_invalid_stored_data")?
                    .lifecycle
                    == Lifecycle::Archived)
        {
            return Err("team_role_inactive".into());
        }
        members.push(RunMember {
            member: member.clone(),
            role,
        });
    }
    for cap in [Capability::Verify, Capability::Review] {
        if !members
            .iter()
            .any(|m| m.member.accepting_tasks && m.member.capabilities.contains(&cap))
        {
            return Err("team_quality_role_missing".into());
        }
    }
    for task in &plan.tasks {
        if !members.iter().any(|m| eligible(m, task)) {
            return Err("team_role_unavailable".into());
        }
    }
    let tasks = plan
        .tasks
        .iter()
        .map(|definition| RunTask {
            definition: definition.clone(),
            status: TaskStatus::Pending,
            attempts: Vec::new(),
            output_hash: None,
        })
        .collect();
    let mut run = TeamRun {
        run_id: plan.run_id.clone(),
        revision: 0,
        control_revision: 1,
        pause_requested: false,
        status: RunStatus::Prepared,
        delivery_status: "unverified".into(),
        plan: plan.clone(),
        team_snapshot: team,
        members,
        tasks,
        created_at_ms: now,
        started_at_ms: None,
        attempts_used: 0,
        reworks_used: 0,
        blocked_reason: None,
        execution_profile_hash: None,
        candidate_hash: plan.baseline_hash.clone(),
        evidence: Vec::new(),
        pending_delivery: None,
        member_admission: Default::default(),
        task_answers: Vec::new(),
        retired_members: Vec::new(),
        assignment_overrides: Default::default(),
    };
    save(
        tx,
        &mut run,
        "prepared",
        json!({"planHash":quality::fingerprint(plan)?}),
    )?;
    serde_json::to_value(run).map_err(|e| e.to_string())
}
fn eligible(member: &RunMember, task: &PlannedTask) -> bool {
    member.member.accepting_tasks && eligible_config(member, task)
}
pub(super) fn admitted(run: &TeamRun, member: &RunMember) -> bool {
    run.member_admission
        .get(&member.member.member_id)
        .copied()
        .unwrap_or(member.member.accepting_tasks)
}
pub(super) fn set_admission(
    tx: &Transaction<'_>,
    run_id: &str,
    control_revision: u64,
    member_id: &str,
    accepting: bool,
) -> Result<Value> {
    let mut run = get(tx, run_id)?;
    if run.control_revision != control_revision {
        return Err("team_control_conflict".into());
    }
    if run.retired_members.contains(&member_id.to_string()) {
        return Err("team_member_retired".into());
    }
    let member = run
        .members
        .iter()
        .find(|m| m.member.member_id == member_id)
        .ok_or("team_member_missing")?;
    if admitted(&run, member) == accepting {
        return serde_json::to_value(run).map_err(|e| e.to_string());
    }
    run.member_admission.insert(member_id.into(), accepting);
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    save(
        tx,
        &mut run,
        "member_admission_changed",
        json!({"memberId":member_id,"acceptingTasks":accepting,"actor":"desktop-user"}),
    )?;
    serde_json::to_value(run).map_err(|e| e.to_string())
}
pub(super) fn eligible_config(member: &RunMember, task: &PlannedTask) -> bool {
    task.member_id
        .as_ref()
        .map_or(true, |id| *id == member.member.member_id)
        && member.role.task_kinds.contains(&task.task_kind)
        && task
            .required_capabilities
            .iter()
            .all(|c| member.member.capabilities.contains(c))
        && scope_contains(&member.member.owned_paths, &task.owned_paths)
}
pub(super) fn active(task: &RunTask) -> bool {
    matches!(
        task.status,
        TaskStatus::Dispatching
            | TaskStatus::Running
            | TaskStatus::Reconciling
            | TaskStatus::Validating
    )
}
pub(super) fn control(
    tx: &Transaction<'_>,
    run_id: &str,
    revision: u64,
    action: &RunControl,
) -> Result<Value> {
    let mut run = get(tx, run_id)?;
    if run.revision != revision {
        return Err("team_revision_conflict".into());
    }
    // Start/resume cannot become an escape hatch around the missing certification.
    if matches!(action, RunControl::Start | RunControl::Resume) {
        return Err("team_execution_unverified".into());
    }
    match action {
        RunControl::Pause if run.status == RunStatus::Running => {
            run.pause_requested = true;
            run.status = RunStatus::Paused;
        }
        RunControl::Stop if !matches!(run.status, RunStatus::Cancelled | RunStatus::Completed) => {
            for task in &mut run.tasks {
                if task.status == TaskStatus::Dispatching
                    && task
                        .attempts
                        .last()
                        .is_some_and(|a| a.send_status == SendStatus::Pending)
                {
                    let a = task.attempts.last_mut().unwrap();
                    a.send_status = SendStatus::Cancelled;
                    a.native_terminal = true;
                    a.write_settled = true;
                    task.status = TaskStatus::Cancelled;
                } else if matches!(
                    task.status,
                    TaskStatus::Pending
                        | TaskStatus::NeedsInput
                        | TaskStatus::Failed
                        | TaskStatus::Validating
                ) {
                    task.status = TaskStatus::Cancelled;
                }
            }
            run.status = if run.tasks.iter().any(active) {
                RunStatus::Stopping
            } else {
                RunStatus::Cancelled
            };
        }
        _ => return Err("team_invalid_run_control".into()),
    }
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    let detail = json!({"action":action,"controlRevision":run.control_revision});
    save(tx, &mut run, "control", detail)?;
    serde_json::to_value(run).map_err(|e| e.to_string())
}
pub(super) fn control_intent(
    tx: &Transaction<'_>,
    run_id: &str,
    control_revision: u64,
    action: &RunControl,
) -> Result<Value> {
    let current = get(tx, run_id)?;
    if current.control_revision != control_revision {
        return Err("team_control_conflict".into());
    }
    control(tx, run_id, current.revision, action)
}

// No Deserialize implementation, no public constructor and no production issuer yet.
// Only a certified native adapter may eventually issue this capability.
#[derive(Clone)]
pub(super) struct ExecutionPermit {
    profile_hash: String,
    require_artifact: bool,
}
pub(super) fn native_permit(
    certificate: &super::native_certification::Certificate,
) -> ExecutionPermit {
    ExecutionPermit {
        profile_hash: certificate.profile_hash().to_string(),
        require_artifact: true,
    }
}
#[cfg(test)]
pub(super) fn fixture_permit() -> ExecutionPermit {
    ExecutionPermit {
        profile_hash: "a".repeat(64),
        require_artifact: false,
    }
}
#[cfg(test)]
pub(super) fn fixture_strict_permit() -> ExecutionPermit {
    ExecutionPermit {
        profile_hash: "a".repeat(64),
        require_artifact: true,
    }
}
#[derive(Clone)]
pub(super) struct HostToken {
    owner: String,
    epoch: u64,
    profile_hash: String,
    require_artifact: bool,
    package_witness: Option<super::delivery::PackageWitness>,
}
impl HostToken {
    pub(super) fn requires_artifact(&self) -> bool {
        self.require_artifact
    }
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(super) fn profile_hash(&self) -> &str {
        &self.profile_hash
    }
}
pub(super) fn attach_package(
    host: &HostToken,
    witness: super::delivery::PackageWitness,
) -> HostToken {
    HostToken {
        owner: host.owner.clone(),
        epoch: host.epoch,
        profile_hash: host.profile_hash.clone(),
        require_artifact: host.require_artifact,
        package_witness: Some(witness),
    }
}
pub(super) fn acquire(
    tx: &Transaction<'_>,
    permit: &ExecutionPermit,
    owner: &str,
    now: u64,
) -> Result<HostToken> {
    id(owner)?;
    hash(&permit.profile_hash)?;
    let old=tx.query_row("SELECT owner,epoch,expires_at,profile_hash FROM dev_team_runtime_host WHERE singleton=1",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).optional().map_err(sql)?;
    let epoch = match old {
        Some((old_owner, epoch, expires, profile)) if expires > integer(now)? => {
            if old_owner != owner || profile != permit.profile_hash {
                return Err("team_host_owned".into());
            }
            u64::try_from(epoch).map_err(|_| "team_invalid_stored_run")?
        }
        Some((_, epoch, _, _)) => u64::try_from(epoch)
            .map_err(|_| "team_invalid_stored_run")?
            .checked_add(1)
            .ok_or("team_revision_limit")?,
        None => 1,
    };
    let expires = now.checked_add(30_000).ok_or("team_invalid_time")?;
    tx.execute("INSERT INTO dev_team_runtime_host(singleton,owner,epoch,expires_at,profile_hash) VALUES(1,?1,?2,?3,?4) ON CONFLICT(singleton) DO UPDATE SET owner=excluded.owner,epoch=excluded.epoch,expires_at=excluded.expires_at,profile_hash=excluded.profile_hash",params![owner,integer(epoch)?,integer(expires)?,permit.profile_hash]).map_err(sql)?;
    Ok(HostToken {
        owner: owner.into(),
        epoch,
        profile_hash: permit.profile_hash.clone(),
        require_artifact: permit.require_artifact,
        package_witness: None,
    })
}
pub(super) fn authorize(tx: &Transaction<'_>, host: &HostToken, now: u64) -> Result<()> {
    let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM dev_team_runtime_host WHERE singleton=1 AND owner=?1 AND epoch=?2 AND expires_at>?3 AND profile_hash=?4)",params![host.owner,integer(host.epoch)?,integer(now)?,host.profile_hash],|r|r.get(0)).map_err(sql)?;
    if !valid {
        return Err("team_stale_host".into());
    }
    Ok(())
}
pub(super) fn renew_owner(tx: &Transaction<'_>, owner: &str, epoch: u64, now: u64) -> Result<()> {
    let changed=tx.execute("UPDATE dev_team_runtime_host SET expires_at=?4 WHERE singleton=1 AND owner=?1 AND epoch=?2 AND expires_at>?3",params![owner,integer(epoch)?,integer(now)?,integer(now.checked_add(30_000).ok_or("team_invalid_time")?)?]).map_err(sql)?;
    if changed != 1 {
        return Err("team_stale_host".into());
    }
    Ok(())
}
pub(super) fn reserve_review(
    tx: &Transaction<'_>,
    run_id: &str,
    member_id: &str,
    now: u64,
) -> Result<()> {
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = get(tx, run_id)?;
    if run.pause_requested || run.status != RunStatus::Completed {
        return Err("team_run_not_settled".into());
    }
    if !run.members.iter().any(|member| {
        member.member.member_id == member_id
            && admitted(&run, member)
            && !run.retired_members.contains(&member.member.member_id)
            && member.member.capabilities.contains(&Capability::Review)
            && !run
                .tasks
                .iter()
                .flat_map(|task| &task.attempts)
                .any(|attempt| attempt.member_id == member_id)
    }) {
        return Err("team_invalid_reviewer".into());
    }
    if run.attempts_used >= run.plan.max_attempts
        || now.saturating_sub(run.started_at_ms.ok_or("team_invalid_time")?)
            >= run.plan.max_duration_ms
    {
        return Err("team_budget_exhausted".into());
    }
    run.attempts_used += 1;
    let attempts_used = run.attempts_used;
    save(
        tx,
        &mut run,
        "independent_review_started",
        json!({"attemptsUsed":attempts_used,"memberId":member_id}),
    )
}
fn authorized_run(tx: &Transaction<'_>, host: &HostToken, run_id: &str) -> Result<TeamRun> {
    let run = get(tx, run_id)?;
    if run.execution_profile_hash.as_ref() != Some(&host.profile_hash) {
        return Err("team_execution_profile_changed".into());
    }
    Ok(run)
}
pub(super) fn start(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = get(tx, run_id)?;
    if run.status != RunStatus::Prepared || now < run.created_at_ms {
        return Err("team_invalid_run_control".into());
    }
    for cap in [Capability::Verify, Capability::Review] {
        if !run
            .members
            .iter()
            .any(|m| admitted(&run, m) && m.member.capabilities.contains(&cap))
        {
            return Err("team_quality_role_missing".into());
        }
    }
    if run.tasks.iter().any(|t| {
        !run.members
            .iter()
            .any(|m| admitted(&run, m) && eligible_config(m, &effective_task(&run, t)))
    }) {
        return Err("team_role_unavailable".into());
    }
    run.status = RunStatus::Running;
    run.started_at_ms = Some(now);
    run.execution_profile_hash = Some(host.profile_hash.clone());
    save(tx, &mut run, "started", json!({"epoch":host.epoch}))?;
    Ok(run)
}
pub(super) fn claim(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.status != RunStatus::Running
        || run.execution_profile_hash.as_ref() != Some(&host.profile_hash)
    {
        return Err("team_run_not_running".into());
    }
    let started = run.started_at_ms.ok_or("team_invalid_stored_run")?;
    if now < started
        || now - started >= run.plan.max_duration_ms
        || run.attempts_used >= run.plan.max_attempts
    {
        return Err("team_budget_exhausted".into());
    }
    let mut query = tx.prepare("SELECT body FROM dev_team_runs").map_err(sql)?;
    for row in query
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        let other: TeamRun =
            serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_invalid_stored_run")?;
        if other.tasks.iter().any(active) {
            return Err("team_serial_resource_busy".into());
        }
    }
    let index = run
        .tasks
        .iter()
        .position(|t| {
            t.status == TaskStatus::Pending
                && t.definition.depends_on.iter().all(|d| {
                    run.tasks
                        .iter()
                        .any(|p| p.definition.id == *d && p.status == TaskStatus::Passed)
                })
        })
        .ok_or("team_no_ready_task")?;
    let task = &run.tasks[index];
    let effective = effective_task(&run, task);
    let authors = run
        .tasks
        .iter()
        .filter(|t| {
            t.definition
                .required_capabilities
                .iter()
                .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate))
        })
        .flat_map(|t| t.attempts.iter().map(|a| &a.member_id))
        .collect::<Vec<_>>();
    let mut eligible_members = run
        .members
        .iter()
        .filter(|m| {
            admitted(&run, m)
                && eligible_config(m, &effective)
                && (!task
                    .definition
                    .required_capabilities
                    .contains(&Capability::Review)
                    || !authors.contains(&&m.member.member_id))
        })
        .collect::<Vec<_>>();
    eligible_members.sort_by_key(|m| &m.member.member_id);
    let member = eligible_members
        .first()
        .ok_or("team_role_unavailable")?
        .member
        .member_id
        .clone();
    let dependencies = task
        .definition
        .depends_on
        .iter()
        .map(|d| {
            let t = run.tasks.iter().find(|t| t.definition.id == *d).unwrap();
            json!({"taskId":d,"outputHash":t.output_hash})
        })
        .collect::<Vec<_>>();
    let input_hash = quality::fingerprint(
        &json!({"planHash":quality::fingerprint(&run.plan)?,"candidateHash":run.candidate_hash,"task":effective,"dependencies":dependencies,"memberId":member,"member":run.members.iter().find(|m|m.member.member_id==member),"answers":run.task_answers,"previousAttempts":task.attempts,"evidence":run.evidence}),
    )?;
    run.attempts_used += 1;
    let dispatch = format!("{}-attempt-{}", run.run_id, run.attempts_used);
    let task = &mut run.tasks[index];
    task.status = TaskStatus::Dispatching;
    task.attempts.push(Attempt {
        dispatch_id: dispatch.clone(),
        member_id: member,
        host_epoch: host.epoch,
        input_hash,
        send_status: SendStatus::Pending,
        native_session_id: None,
        native_turn_id: None,
        native_terminal: false,
        native_outcome: None,
        write_settled: false,
        candidate_hash: None,
        cancellation: Cancellation::default(),
        summary: None,
    });
    save(
        tx,
        &mut run,
        "claimed",
        json!({"dispatchId":dispatch,"epoch":host.epoch}),
    )?;
    Ok(run)
}
pub(super) fn resume(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    expected_revision: u64,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.revision != expected_revision {
        return Err("team_revision_conflict".into());
    }
    if !run.pause_requested
        || run.blocked_reason.as_deref() == Some("finalization_stop_requested")
        || matches!(run.status, RunStatus::Stopping | RunStatus::Cancelled)
    {
        return Err("team_invalid_run_control".into());
    }
    run.pause_requested = false;
    run.status = if run.blocked_reason.is_some() {
        RunStatus::Blocked
    } else if run.tasks.iter().all(|t| t.status == TaskStatus::Passed) {
        RunStatus::Completed
    } else {
        RunStatus::Running
    };
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    save(tx, &mut run, "resumed", json!({"epoch":host.epoch}))?;
    Ok(run)
}
pub(super) fn begin_send(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.status != RunStatus::Running {
        return Err("team_run_not_running".into());
    }
    let started = run.started_at_ms.ok_or("team_invalid_stored_run")?;
    if now < started || now - started >= run.plan.max_duration_ms {
        return Err("team_budget_exhausted".into());
    }
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_attempt_missing")?;
    let attempt = task.attempts.last_mut().unwrap();
    if task.status != TaskStatus::Dispatching
        || attempt.host_epoch != host.epoch
        || attempt.send_status != SendStatus::Pending
    {
        return Err("team_send_already_claimed".into());
    }
    attempt.send_status = SendStatus::Dispatching;
    save(tx, &mut run, "sending", json!({"dispatchId":dispatch}))?;
    Ok(run)
}

#[derive(serde::Serialize)]
pub(super) enum Receipt {
    Accepted { session: String, turn: String },
    NotSent,
    Unknown,
}
fn inbox(
    tx: &Transaction<'_>,
    run_id: &str,
    event_id: &str,
    payload: &Value,
) -> Result<Option<TeamRun>> {
    id(event_id)?;
    let fingerprint = quality::fingerprint(payload)?;
    let old = tx
        .query_row(
            "SELECT fingerprint FROM dev_team_runtime_inbox WHERE run_id=?1 AND event_id=?2",
            params![run_id, event_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql)?;
    match old {
        Some(old) => {
            if old != fingerprint {
                return Err("team_event_reused".into());
            }
            Ok(Some(get(tx, run_id)?))
        }
        None => Ok(None),
    }
}
fn remember(tx: &Transaction<'_>, run: &TeamRun, event_id: &str, payload: &Value) -> Result<()> {
    tx.execute("INSERT INTO dev_team_runtime_inbox(run_id,event_id,fingerprint,revision) VALUES(?1,?2,?3,?4)",params![run.run_id,event_id,quality::fingerprint(payload)?,integer(run.revision)?]).map_err(sql)?;
    Ok(())
}
pub(super) fn receipt(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    event_id: &str,
    receipt: Receipt,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let payload = json!({"kind":"receipt","dispatch":dispatch,"receipt":receipt});
    if let Some(old) = inbox(tx, run_id, event_id, &payload)? {
        return Ok(old);
    }
    let mut run = authorized_run(tx, host, run_id)?;
    if let Receipt::Accepted { session, turn } = &receipt {
        text(session, 200, true)?;
        text(turn, 200, true)?;
        let member = run
            .tasks
            .iter()
            .filter_map(|t| t.attempts.last())
            .find(|a| a.dispatch_id == dispatch)
            .ok_or("team_stale_attempt")?
            .member_id
            .clone();
        let mut query = tx.prepare("SELECT body FROM dev_team_runs").map_err(sql)?;
        for row in query
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql)?
        {
            let other: TeamRun =
                serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_invalid_stored_run")?;
            if other.tasks.iter().flat_map(|t| &t.attempts).any(|a| {
                a.dispatch_id != dispatch
                    && a.native_session_id.as_ref() == Some(session)
                    && a.native_turn_id.as_ref() == Some(turn)
            }) {
                return Err("team_native_turn_reused".into());
            }
            if other.tasks.iter().flat_map(|t| &t.attempts).any(|a| {
                a.native_session_id.as_ref() == Some(session)
                    && (other.run_id != run_id || a.member_id != member)
            }) {
                return Err("team_native_session_reused".into());
            }
        }
    }
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_stale_attempt")?;
    let a = task.attempts.last_mut().unwrap();
    if !matches!(a.send_status, SendStatus::Dispatching | SendStatus::Unknown) {
        return Err("team_invalid_receipt".into());
    }
    match receipt {
        Receipt::Accepted { session, turn } => {
            text(&session, 200, true)?;
            text(&turn, 200, true)?;
            a.send_status = SendStatus::Accepted;
            a.native_session_id = Some(session);
            a.native_turn_id = Some(turn);
            task.status = TaskStatus::Running;
        }
        Receipt::NotSent => {
            a.send_status = SendStatus::NotSent;
            a.native_terminal = true;
            a.write_settled = true;
            task.status = if run.status == RunStatus::Stopping {
                TaskStatus::Cancelled
            } else {
                TaskStatus::Pending
            };
        }
        Receipt::Unknown => {
            a.send_status = SendStatus::Unknown;
            task.status = TaskStatus::Reconciling;
        }
    }
    if run.status == RunStatus::Stopping && !run.tasks.iter().any(active) {
        run.status = RunStatus::Cancelled;
    }
    save(tx, &mut run, "receipt", payload.clone())?;
    remember(tx, &run, event_id, &payload)?;
    Ok(run)
}

#[derive(serde::Serialize)]
pub(super) enum NativeOutcome {
    Completed,
    Failed,
    NeedsInput,
}
/// Only the private native adapter calls this after positively draining an uncertain launch.
pub(super) fn aborted_send(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    input: &str,
    candidate: &str,
    summary: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    hash(candidate)?;
    text(summary, 4000, true)?;
    let mut run = authorized_run(tx, host, run_id)?;
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_stale_attempt")?;
    let a = task.attempts.last_mut().unwrap();
    if a.input_hash != input
        || a.native_terminal
        || a.native_session_id.is_some()
        || a.native_turn_id.is_some()
        || !matches!(a.send_status, SendStatus::Unknown | SendStatus::Dispatching)
    {
        return Err("team_terminal_mismatch".into());
    }
    a.send_status = SendStatus::Cancelled;
    a.native_terminal = true;
    a.native_outcome = Some("failed".into());
    a.write_settled = true;
    a.candidate_hash = Some(candidate.into());
    a.summary = Some(summary.into());
    task.status = if run.status == RunStatus::Stopping {
        TaskStatus::Cancelled
    } else {
        TaskStatus::Failed
    };
    run.candidate_hash = candidate.into();
    run.status = if run.status == RunStatus::Stopping {
        RunStatus::Cancelled
    } else {
        RunStatus::Blocked
    };
    run.blocked_reason = Some("execution_failed".into());
    save(
        tx,
        &mut run,
        "native_launch_aborted_and_drained",
        json!({"dispatchId":dispatch,"candidateHash":candidate,"summary":summary}),
    )?;
    Ok(run)
}
#[derive(serde::Serialize)]
pub(super) struct Terminal {
    pub session: String,
    pub turn: String,
    pub input_hash: String,
    pub outcome: NativeOutcome,
    pub write_settled: bool,
    pub candidate_hash: Option<String>,
    pub summary: Option<String>,
}
pub(super) fn terminal(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    event_id: &str,
    fact: Terminal,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    if let Some(candidate) = &fact.candidate_hash {
        hash(candidate)?;
    }
    let payload = json!({"kind":"terminal","dispatch":dispatch,"fact":fact});
    if let Some(old) = inbox(tx, run_id, event_id, &payload)? {
        return Ok(old);
    }
    let mut run = authorized_run(tx, host, run_id)?;
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_stale_attempt")?;
    let a = task.attempts.last_mut().unwrap();
    if a.send_status != SendStatus::Accepted
        || !matches!(task.status, TaskStatus::Running | TaskStatus::Reconciling)
        || a.native_session_id.as_ref() != Some(&fact.session)
        || a.native_turn_id.as_ref() != Some(&fact.turn)
        || a.input_hash != fact.input_hash
    {
        return Err("team_terminal_mismatch".into());
    }
    let outcome = encode(&fact.outcome)?;
    if a.native_outcome.as_ref().is_some_and(|old| old != &outcome) {
        return Err("team_terminal_conflict".into());
    }
    if let Some(summary) = &fact.summary {
        text(summary, 4000, false)?;
    }
    if let Some(summary) = &fact.summary {
        a.summary = Some(summary.clone());
    }
    a.native_outcome = Some(outcome);
    a.native_terminal = true;
    a.write_settled = fact.write_settled;
    if !fact.write_settled {
        task.status = TaskStatus::Reconciling;
    } else if run.status == RunStatus::Stopping {
        task.status = TaskStatus::Cancelled;
    } else {
        let writes = task
            .definition
            .required_capabilities
            .iter()
            .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate));
        if let Some(candidate) = fact.candidate_hash {
            hash(&candidate)?;
            if !writes && candidate != run.candidate_hash {
                return Err("team_readonly_candidate_changed".into());
            }
            run.candidate_hash = candidate.clone();
            a.candidate_hash = Some(candidate);
        } else if writes {
            return Err("team_candidate_missing".into());
        }
        match fact.outcome {
            NativeOutcome::Completed => {
                if a.candidate_hash.is_none() {
                    return Err("team_candidate_missing".into());
                }
                task.status = TaskStatus::Validating;
            }
            NativeOutcome::Failed => {
                task.status = TaskStatus::Failed;
                run.status = if run.pause_requested {
                    RunStatus::Paused
                } else {
                    RunStatus::Blocked
                };
                run.blocked_reason = Some("execution_failed".into());
            }
            NativeOutcome::NeedsInput => {
                task.status = TaskStatus::NeedsInput;
                run.status = if run.pause_requested {
                    RunStatus::Paused
                } else {
                    RunStatus::Blocked
                };
                run.blocked_reason = Some("needs_input".into());
            }
        }
    }
    if run.status == RunStatus::Stopping && !run.tasks.iter().any(active) {
        run.status = RunStatus::Cancelled;
    }
    save(tx, &mut run, "terminal", payload.clone())?;
    remember(tx, &run, event_id, &payload)?;
    Ok(run)
}
pub(super) fn pass_task(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    task_id: &str,
    evidence: &[CheckEvidence],
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if !matches!(run.status, RunStatus::Running | RunStatus::Paused) {
        return Err("team_run_not_running".into());
    }
    let binding = quality::binding(&run.plan)?;
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.definition.id == task_id)
        .ok_or("team_task_missing")?;
    if task.status != TaskStatus::Validating {
        return Err("team_task_not_validating".into());
    }
    let a = task.attempts.last().ok_or("team_attempt_missing")?;
    let candidate = a.candidate_hash.clone().ok_or("team_candidate_missing")?;
    if let Err(error) = quality::verify_selected(
        &run.plan.quality_policy,
        &binding,
        &quality::VerificationScope::Task {
            task_id: task_id.into(),
            dispatch_id: a.dispatch_id.clone(),
            input_manifest_hash: a.input_hash.clone(),
        },
        &task.definition.validation_check_ids,
        &candidate,
        &host.profile_hash,
        evidence,
    ) {
        if error != "team_checks_failed" {
            return Err(error);
        }
        task.status = TaskStatus::Failed;
        run.status = if run.pause_requested {
            RunStatus::Paused
        } else {
            RunStatus::Blocked
        };
        run.blocked_reason = Some("verification_failed".into());
        let body = json!({"taskId":task_id,"dispatchId":a.dispatch_id,"checks":evidence});
        record_evidence(tx, &mut run, body)?;
        save(
            tx,
            &mut run,
            "verification_failed",
            json!({"taskId":task_id}),
        )?;
        return Ok(run);
    }
    task.output_hash = Some(candidate.clone());
    task.status = TaskStatus::Passed;
    run.candidate_hash = candidate;
    let body = json!({"taskId":task_id,"dispatchId":a.dispatch_id,"checks":evidence});
    record_evidence(tx, &mut run, body)?;
    if run.tasks.iter().all(|t| t.status == TaskStatus::Passed) {
        run.status = if run.pause_requested {
            RunStatus::Paused
        } else {
            RunStatus::Completed
        };
    }
    save(tx, &mut run, "task_passed", json!({"taskId":task_id}))?;
    Ok(run)
}
pub(super) fn retry_failed(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    task_id: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if !matches!(run.status, RunStatus::Blocked | RunStatus::Paused)
        || !matches!(
            run.blocked_reason.as_deref(),
            Some("execution_failed" | "verification_failed")
        )
    {
        return Err("team_retry_not_allowed".into());
    }
    if run.reworks_used >= run.plan.max_reworks {
        return Err("team_rework_exhausted".into());
    }
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.definition.id == task_id)
        .ok_or("team_task_missing")?;
    if task.status != TaskStatus::Failed
        || !task
            .attempts
            .last()
            .is_some_and(|a| a.native_terminal && a.write_settled)
    {
        return Err("team_retry_not_allowed".into());
    }
    task.status = TaskStatus::Pending;
    run.reworks_used += 1;
    run.status = if run.pause_requested {
        RunStatus::Paused
    } else {
        RunStatus::Running
    };
    run.blocked_reason = None;
    save(tx, &mut run, "repair_queued", json!({"taskId":task_id}))?;
    Ok(run)
}
/// Only the native engine calls this after fresh certification, exclusive window/Job
/// reclamation and a physical scan of the owned candidate. It never accepts model facts.
pub(super) fn recertify_native(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    observed_revision: u64,
    actual_candidate: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    hash(actual_candidate)?;
    let mut run = get(tx, run_id)?;
    if run.revision != observed_revision {
        return Err("team_revision_conflict".into());
    }
    if run.status == RunStatus::Cancelled || run.delivered() {
        return Err("team_native_recertification_not_allowed".into());
    }
    let unsettled_writer = run.tasks.iter().any(|task| {
        active_status(&task.status)
            && task
                .definition
                .required_capabilities
                .iter()
                .any(|capability| {
                    matches!(
                        capability,
                        Capability::EditCandidate | Capability::Integrate
                    )
                })
            && task.attempts.last().is_some_and(|attempt| {
                !attempt.write_settled
                    && matches!(
                        attempt.send_status,
                        SendStatus::Dispatching | SendStatus::Accepted | SendStatus::Unknown
                    )
            })
    });
    if actual_candidate != run.candidate_hash && !unsettled_writer {
        return Err("team_candidate_contents_mismatch".into());
    }
    if run.execution_profile_hash.as_ref() == Some(&host.profile_hash) {
        return Ok(run);
    }
    let previous_profile = run
        .execution_profile_hash
        .replace(host.profile_hash.clone());
    let previous_proposal = run.pending_delivery.take();
    run.delivery_status = "unverified".into();
    // Evidence and published packages remain audit history. Only reusable stage
    // proofs are invalidated; current-profile gates must produce a new proposal.
    tx.execute(
        "DELETE FROM dev_team_pipeline_stages WHERE run_id=?1",
        [run_id],
    )
    .map_err(sql)?;
    save(
        tx,
        &mut run,
        "native_execution_recertified",
        json!({"previousProfileHash":previous_profile,"profileHash":host.profile_hash,
            "actualCandidateHash":actual_candidate,"previousProposal":previous_proposal}),
    )?;
    Ok(run)
}
pub(super) fn recover(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    let before = quality::fingerprint(&run)?;
    for task in &mut run.tasks {
        if let Some(a) = task.attempts.last_mut() {
            if a.host_epoch != host.epoch && active_status(&task.status) {
                if a.send_status == SendStatus::Pending {
                    a.send_status = SendStatus::NotSent;
                    a.native_terminal = true;
                    a.write_settled = true;
                    task.status = if run.status == RunStatus::Stopping {
                        TaskStatus::Cancelled
                    } else {
                        TaskStatus::Pending
                    };
                } else {
                    if a.send_status == SendStatus::Dispatching {
                        a.send_status = SendStatus::Unknown;
                    }
                    if task.status != TaskStatus::Validating {
                        task.status = TaskStatus::Reconciling;
                    }
                }
            }
        }
    }
    if run.status == RunStatus::Stopping && !run.tasks.iter().any(active) {
        run.status = RunStatus::Cancelled;
    }
    if quality::fingerprint(&run)? != before {
        save(tx, &mut run, "recovery", json!({"epoch":host.epoch}))?;
    }
    Ok(run)
}
fn active_status(status: &TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Dispatching
            | TaskStatus::Running
            | TaskStatus::Reconciling
            | TaskStatus::Validating
    )
}
/// The caller drives this from its owned service; expiration never fabricates a write barrier.
pub(super) fn watchdog(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let run = authorized_run(tx, host, run_id)?;
    let expired = run
        .started_at_ms
        .is_some_and(|start| now >= start && now - start >= run.plan.max_duration_ms);
    if !expired
        || matches!(
            run.status,
            RunStatus::Stopping | RunStatus::Cancelled | RunStatus::Completed
        )
    {
        return Ok(run);
    }
    let mut stopped: TeamRun =
        serde_json::from_value(control(tx, run_id, run.revision, &RunControl::Stop)?)
            .map_err(|_| "team_invalid_stored_run")?;
    stopped.blocked_reason = Some("run_timeout".into());
    save(tx, &mut stopped, "deadline_expired", json!({"atMs":now}))?;
    Ok(stopped)
}
pub(super) fn exhausted(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    now: u64,
) -> Result<()> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.status == RunStatus::Running
        && !run.tasks.iter().any(active)
        && run.attempts_used >= run.plan.max_attempts
    {
        run.status = RunStatus::Blocked;
        run.blocked_reason = Some("attempt_budget_exhausted".into());
        save(
            tx,
            &mut run,
            "attempt_budget_exhausted",
            json!({"atMs":now}),
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(super) struct CancelTicket {
    pub dispatch_id: String,
    pub request: u32,
    pub session: String,
    pub turn: String,
}
pub(super) fn reserve_cancel(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    now: u64,
) -> Result<Option<CancelTicket>> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.status != RunStatus::Stopping {
        return Ok(None);
    }
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_stale_attempt")?;
    if !active_status(&task.status) {
        return Ok(None);
    }
    let a = task.attempts.last_mut().unwrap();
    if a.send_status != SendStatus::Accepted
        || a.cancellation.next_retry_at_ms > now
        || a.cancellation.requests >= 5
    {
        return Ok(None);
    }
    let session = a
        .native_session_id
        .clone()
        .ok_or("team_native_identity_missing")?;
    let turn = a
        .native_turn_id
        .clone()
        .ok_or("team_native_identity_missing")?;
    a.cancellation.requests += 1;
    let request = a.cancellation.requests;
    a.cancellation.next_retry_at_ms = now
        .checked_add(1000u64 << request.min(5))
        .ok_or("team_invalid_time")?;
    let ticket = CancelTicket {
        dispatch_id: dispatch.into(),
        request,
        session,
        turn,
    };
    save(
        tx,
        &mut run,
        "cancel_requested",
        json!({"dispatchId":dispatch,"request":request}),
    )?;
    Ok(Some(ticket))
}
pub(super) fn cancel_result(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    ticket: &CancelTicket,
    error: Option<&str>,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    let task = run
        .tasks
        .iter_mut()
        .find(|t| {
            t.attempts
                .last()
                .is_some_and(|a| a.dispatch_id == ticket.dispatch_id)
        })
        .ok_or("team_stale_attempt")?;
    let a = task.attempts.last_mut().unwrap();
    if a.cancellation.requests != ticket.request
        || a.native_session_id.as_ref() != Some(&ticket.session)
        || a.native_turn_id.as_ref() != Some(&ticket.turn)
    {
        return Err("team_stale_cancel".into());
    }
    if let Some(error) = error {
        text(error, 2000, true)?;
    }
    a.cancellation.last_error = error.map(str::to_owned);
    // An acknowledgement never releases the writer; terminal + write proof are still required.
    save(
        tx,
        &mut run,
        "cancel_result",
        json!({"dispatchId":ticket.dispatch_id,"request":ticket.request,"error":error}),
    )?;
    Ok(run)
}

pub(super) fn disconnected(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    dispatch: &str,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    let mut run = authorized_run(tx, host, run_id)?;
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.attempts.last().is_some_and(|a| a.dispatch_id == dispatch))
        .ok_or("team_stale_attempt")?;
    if task.status == TaskStatus::Running {
        task.status = TaskStatus::Reconciling;
        save(
            tx,
            &mut run,
            "native_disconnected",
            json!({"dispatchId":dispatch}),
        )?;
    }
    Ok(run)
}
pub(super) fn finalize(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    candidate: &str,
    checks: &[CheckEvidence],
    review: &ReviewEvidence,
    delivery: &DeliveryEvidence,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.delivered() {
        return Err("team_delivery_already_accepted".into());
    }
    if run.candidate_hash != candidate {
        return Err("team_stale_candidate".into());
    }
    if !delivery.manual_accepted_ids.is_empty() {
        return Err("team_manual_acceptance_untrusted".into());
    }
    let mut authoritative = delivery.clone();
    if host.require_artifact {
        if !host
            .package_witness
            .as_ref()
            .is_some_and(|w| w.matches(&run, &delivery.package_hash))
        {
            return Err("team_delivery_verification_required".into());
        }
        super::delivery::record_matches(tx, &run, &delivery.package_hash)?;
    }
    authoritative.manual_accepted_ids =
        super::operator::accepted(tx, &run, candidate, &delivery.package_hash)?;
    let automatic=super::autonomous::for_run(tx,run_id)?.is_some();
    if automatic {
        super::integration::verify_receipt(tx,&run,&delivery.package_hash,&host.profile_hash)?;
        quality::verify_automated_delivery(&run,candidate,&host.profile_hash,checks,review,&authoritative)?;
    } else { quality::accept_delivery(
        &run,
        candidate,
        &host.profile_hash,
        checks,
        review,
        &authoritative,
    )?; }
    run.delivery_status = if automatic {"automated"}else{"accepted"}.into();
    record_evidence(
        tx,
        &mut run,
        json!({"candidateHash":candidate,"checks":checks,"review":review,"delivery":authoritative}),
    )?;
    save(
        tx,
        &mut run,
        if automatic {"delivery_automated"}else{"delivery_accepted"},
        json!({"candidateHash":candidate,"packageHash":delivery.package_hash}),
    )?;
    Ok(run)
}

pub(super) fn propose_delivery(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    candidate: &str,
    checks: &[CheckEvidence],
    review: &ReviewEvidence,
    delivery: &DeliveryEvidence,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.delivered() {
        return Err("team_delivery_already_accepted".into());
    }
    if !delivery.manual_accepted_ids.is_empty() {
        return Err("team_manual_acceptance_untrusted".into());
    }
    quality::verify_automated_delivery(
        &run,
        candidate,
        &host.profile_hash,
        checks,
        review,
        delivery,
    )?;
    if host.require_artifact {
        if !host
            .package_witness
            .as_ref()
            .is_some_and(|w| w.matches(&run, &delivery.package_hash))
        {
            return Err("team_delivery_verification_required".into());
        }
        super::delivery::record_matches(tx, &run, &delivery.package_hash)?;
    }
    let plan_hash = quality::fingerprint(&run.plan)?;
    if run.pending_delivery.as_ref().is_some_and(|p| {
        p.candidate_hash == candidate
            && p.package_hash == delivery.package_hash
            && p.plan_hash == plan_hash
    }) {
        return Ok(run);
    }
    record_evidence(
        tx,
        &mut run,
        json!({"candidateHash":candidate,"checks":checks,"review":review,"delivery":delivery}),
    )?;
    run.pending_delivery = Some(DeliveryProposal {
        candidate_hash: candidate.into(),
        package_hash: delivery.package_hash.clone(),
        plan_hash,
        evidence_id: run.evidence.last().unwrap().clone(),
    });
    run.delivery_status = if super::autonomous::for_run(tx,run_id)?.is_some(){"integrating"}else{"needsUserValidation"}.into();
    save(
        tx,
        &mut run,
        "delivery_proposed",
        json!({"candidateHash":candidate,"packageHash":delivery.package_hash}),
    )?;
    Ok(run)
}

pub(super) fn effective_task(run: &TeamRun, task: &RunTask) -> PlannedTask {
    let mut definition = task.definition.clone();
    if let Some(member) = run.assignment_overrides.get(&definition.id) {
        definition.member_id = Some(member.clone());
    }
    definition
}

pub(super) fn final_repair(
    tx: &Transaction<'_>,
    host: &HostToken,
    run_id: &str,
    task_id: Option<&str>,
    proof: Value,
    now: u64,
) -> Result<TeamRun> {
    authorize(tx, host, now)?;
    super::amendments::ensure_run_current(tx,run_id)?;
    let mut run = authorized_run(tx, host, run_id)?;
    if run.status != RunStatus::Completed
        || run.pause_requested
        || run.tasks.iter().any(active)
        || run.delivered()
    {
        return Err("team_retry_not_allowed".into());
    }
    if let Some(task_id) = task_id {
        let selected = run
            .tasks
            .iter()
            .find(|t| t.definition.id == task_id)
            .ok_or("team_task_missing")?;
        if selected.status != TaskStatus::Passed
            || !selected
                .definition
                .required_capabilities
                .iter()
                .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate))
        {
            return Err("team_invalid_repair_owner".into());
        }
        // A global regression may span independent modules. Reopen the whole
        // autonomous plan so every original scope gets another checked turn.
        let whole_plan=run.tasks.len()>1 && super::autonomous::for_run(tx,run_id)?.is_some();
        let repair_id=if whole_plan {run.tasks.iter().find(|t|t.definition.depends_on.is_empty()).ok_or("team_dependency_cycle")?.definition.id.as_str()} else {task_id};
        let mut affected = if whole_plan {run.tasks.iter().map(|t|t.definition.id.clone()).collect()} else {std::collections::BTreeSet::from([task_id.to_string()])};
        let repair_id=repair_id.to_string();
        loop {
            let previous = affected.len();
            for task in &run.tasks {
                if task
                    .definition
                    .depends_on
                    .iter()
                    .any(|id| affected.contains(id))
                {
                    affected.insert(task.definition.id.clone());
                }
            }
            if previous == affected.len() {
                break;
            }
        }
        for task in &mut run.tasks {
            if affected.contains(&task.definition.id) {
                task.status = if task.definition.id == repair_id {
                    TaskStatus::Failed
                } else {
                    TaskStatus::Pending
                };
                task.output_hash = None;
            }
        }
        run.blocked_reason = Some("verification_failed".into());
        run.delivery_status = "unverified".into();
    } else {
        run.blocked_reason = Some("final_review_blocked".into());
        run.delivery_status = "blocked".into();
    }
    run.pending_delivery = None;
    run.status = RunStatus::Blocked;
    record_evidence(tx, &mut run, proof)?;
    save(
        tx,
        &mut run,
        "final_validation_failed",
        json!({"taskId":task_id}),
    )?;
    Ok(run)
}
/// Called only after the native service has positively drained its finalization workers.
pub(super) fn cancel_finalization(tx: &Transaction<'_>, id: &str) -> Result<()> {
    let mut run = get(tx, id)?;
    if run.status != RunStatus::Completed
        || run.delivered()
        || run.tasks.iter().any(active)
    {
        return Err("team_invalid_run_control".into());
    }
    run.status = RunStatus::Cancelled;
    run.pause_requested = false;
    run.blocked_reason = None;
    run.pending_delivery = None;
    run.delivery_status = "unverified".into();
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    save(
        tx,
        &mut run,
        "finalization_stopped_after_drain",
        json!({"actor":if super::autonomous::for_run(tx,id)?.is_some(){"conversation-user"}else{"desktop-user"}}),
    )
}
/// Trusted engine call only: its owned process tree has drained and disk bytes were scanned.
pub(super) fn stop_after_drain(tx:&Transaction<'_>,host:&HostToken,id:&str,actual_hash:&str,now:u64)->Result<()> {
    authorize(tx,host,now)?;hash(actual_hash)?;let mut run=get(tx,id)?;
    let job=super::native_service::for_run(tx,id)?;
    if run.delivered()||!matches!(job["status"].as_str(),Some("stopping"|"cancelled")){return Err("team_invalid_run_control".into())}
    settle_drained_tasks(&mut run);run.status=RunStatus::Cancelled;run.delivery_status="unverified".into();run.pause_requested=false;run.pending_delivery=None;run.blocked_reason=None;run.candidate_hash=actual_hash.into();
    run.control_revision=run.control_revision.checked_add(1).ok_or("team_revision_limit")?;
    save(tx,&mut run,"stopped_after_drain",json!({"actualCandidateHash":actual_hash,"actor":"conversation-user"}))
}
fn settle_drained_tasks(run:&mut TeamRun){
    for task in &mut run.tasks {if task.status!=TaskStatus::Passed {task.status=TaskStatus::Cancelled;
        if let Some(a)=task.attempts.last_mut(){a.native_terminal=true;a.write_settled=true;if !matches!(a.send_status,SendStatus::Accepted|SendStatus::NotSent){a.send_status=SendStatus::Cancelled;}}}}
}
/// Trusted engine call only: its owned process tree has drained and disk bytes were scanned.
pub(super) fn supersede_after_drain(tx:&Transaction<'_>,host:&HostToken,id:&str,actual_hash:&str,now:u64)->Result<()> {
    authorize(tx,host,now)?;hash(actual_hash)?;let mut run=get(tx,id)?;
    if run.delivered()||run.blocked_reason.as_deref()==Some("finalization_stop_requested"){return Err("team_execution_stopped".into())}
    if !super::amendments::requested(super::amendments::ensure_run_current(tx,id))?{return Err("team_replan_not_requested".into())}
    settle_drained_tasks(&mut run);
    run.status=RunStatus::Cancelled;run.delivery_status="superseded".into();run.pause_requested=false;run.pending_delivery=None;run.candidate_hash=actual_hash.into();
    run.control_revision=run.control_revision.checked_add(1).ok_or("team_revision_limit")?;
    save(tx,&mut run,"superseded_after_drain",json!({"actualCandidateHash":actual_hash,"actor":"conversation-user"}))
}
