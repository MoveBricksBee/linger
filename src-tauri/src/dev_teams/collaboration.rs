//! Desktop-only decisions and safe member handover. No native facts can be supplied here.
use super::{controller as c, quality, run_types::*, types::*, Result};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
fn control(run: &TeamRun, expected: u64) -> Result<()> {
    if run.control_revision != expected {
        return Err("team_control_conflict".into());
    }
    Ok(())
}
fn settled(run: &TeamRun) -> bool {
    !run.tasks.iter().any(c::active)
        && run
            .tasks
            .iter()
            .flat_map(|t| &t.attempts)
            .all(|a| a.native_terminal && a.write_settled)
}
fn save(tx: &Transaction<'_>, run: &mut TeamRun, kind: &str, body: Value) -> Result<Value> {
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    c::save(tx, run, kind, body)?;
    serde_json::to_value(run).map_err(|e| e.to_string())
}
pub(super) fn answer(
    tx: &Transaction<'_>,
    run_id: &str,
    expected: u64,
    task_id: &str,
    dispatch_id: &str,
    answer: &str,
) -> Result<Value> {answer_as(tx,run_id,expected,task_id,dispatch_id,answer,"desktop-user")}
pub(super) fn answer_as(tx:&Transaction<'_>,run_id:&str,expected:u64,task_id:&str,dispatch_id:&str,answer:&str,actor:&str)->Result<Value>{
    if !matches!(actor,"desktop-user"|"phone-user"){return Err("team_invalid_answer_actor".into());}
    text(answer, 8000, true)?;
    let mut run = c::get(tx, run_id)?;
    control(&run, expected)?;
    if !matches!(run.status, RunStatus::Blocked | RunStatus::Paused)
        || !settled(&run)
        || run.task_answers.len() >= 128
    {
        return Err("team_answer_not_ready".into());
    }
    let task = run
        .tasks
        .iter_mut()
        .find(|t| t.definition.id == task_id)
        .ok_or("team_task_missing")?;
    if task.status != TaskStatus::NeedsInput {
        return Err("team_answer_not_ready".into());
    }
    let a = task.attempts.last().ok_or("team_attempt_missing")?;
    if a.dispatch_id != dispatch_id {
        return Err("team_stale_attempt".into());
    }
    let question = a
        .summary
        .as_ref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("team_question_missing")?;
    let entry = TaskAnswer {
        task_id: task_id.into(),
        dispatch_id: dispatch_id.into(),
        question_hash: quality::fingerprint(question)?,
        answer: answer.into(),
        actor: actor.into(),
    };
    if run
        .task_answers
        .iter()
        .map(|v| v.answer.len())
        .sum::<usize>()
        + answer.len()
        > 32000
    {
        return Err("team_answer_limit".into());
    }
    run.task_answers.push(entry);
    task.status = TaskStatus::Pending;
    run.status = if run.pause_requested {
        RunStatus::Paused
    } else {
        RunStatus::Running
    };
    run.blocked_reason = None;
    save(
        tx,
        &mut run,
        "user_answer",
        json!({"taskId":task_id,"dispatchId":dispatch_id,"actor":actor}),
    )
}
pub(super) fn replace(
    tx: &Transaction<'_>,
    run_id: &str,
    expected: u64,
    old_id: &str,
    new: &Member,
) -> Result<Value> {
    let mut run = c::get(tx, run_id)?;
    control(&run, expected)?;
    if !matches!(
        run.status,
        RunStatus::Prepared | RunStatus::Paused | RunStatus::Blocked
    ) || !settled(&run)
    {
        return Err("team_handover_not_settled".into());
    }
    if run.members.len() >= 128
        || run
            .members
            .iter()
            .any(|m| m.member.member_id == new.member_id)
        || !new.accepting_tasks
    {
        return Err("team_invalid_replacement".into());
    }
    if !run.members.iter().any(|m| m.member.member_id == old_id)
        || run.retired_members.contains(&old_id.to_string())
    {
        return Err("team_member_missing".into());
    }
    let mut validation = run.team_snapshot.clone();
    validation.members = vec![new.clone()];
    validation.validate()?;
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_roles WHERE id=?1 AND revision=?2",
            params![
                new.role_ref.role_id,
                i64::try_from(new.role_ref.revision).map_err(|_| "team_revision_limit")?
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_role_missing")?;
    let role: Role = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
    let latest: String = tx
        .query_row(
            "SELECT body FROM dev_team_roles WHERE id=?1 ORDER BY revision DESC LIMIT 1",
            [&new.role_ref.role_id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if role.lifecycle != Lifecycle::Active
        || serde_json::from_str::<Role>(&latest)
            .map_err(|_| "team_invalid_stored_data")?
            .lifecycle
            == Lifecycle::Archived
    {
        return Err("team_role_inactive".into());
    }
    if new
        .capabilities
        .iter()
        .any(|c| !role.capabilities.contains(c))
        || !scope_contains(&role.owned_paths, &new.owned_paths)
    {
        return Err("team_member_exceeds_role".into());
    }
    run.member_admission.insert(old_id.into(), false);
    run.retired_members.push(old_id.into());
    run.member_admission.insert(new.member_id.clone(), true);
    run.members.push(RunMember {
        member: new.clone(),
        role,
    });
    for task in &run.tasks {
        if task.status != TaskStatus::Passed
            && c::effective_task(&run, task).member_id.as_deref() == Some(old_id)
        {
            run.assignment_overrides
                .insert(task.definition.id.clone(), new.member_id.clone());
        }
    }
    let admitted = |m: &RunMember| {
        run.member_admission
            .get(&m.member.member_id)
            .copied()
            .unwrap_or(m.member.accepting_tasks)
    };
    for cap in [Capability::Verify, Capability::Review] {
        if !run
            .members
            .iter()
            .any(|m| admitted(m) && m.member.capabilities.contains(&cap))
        {
            return Err("team_quality_role_missing".into());
        }
    }
    for task in &run.tasks {
        if task.status != TaskStatus::Passed
            && !run
                .members
                .iter()
                .any(|m| admitted(m) && c::eligible_config(m, &c::effective_task(&run, task)))
        {
            return Err("team_role_unavailable".into());
        }
    }
    save(
        tx,
        &mut run,
        "member_replaced",
        json!({"previousMemberId":old_id,"memberId":new.member_id}),
    )
}
pub(super) fn archive(tx: &Transaction<'_>, run_id: &str, expected: u64) -> Result<Value> {
    let mut run = c::get(tx, run_id)?;
    control(&run, expected)?;
    if !settled(&run)
        || !(run.status == RunStatus::Cancelled
            || (run.status == RunStatus::Completed
                && matches!(run.delivery_status.as_str(), "accepted" | "automated" | "rejected")))
    {
        return Err("team_archive_not_ready".into());
    }
    tx.execute(
        "INSERT INTO dev_team_run_archive(run_id) VALUES(?1) ON CONFLICT DO NOTHING",
        [run_id],
    )
    .map_err(sql)?;
    save(tx, &mut run, "run_archived", json!({}))
}
pub(super) fn defects(tx: &Transaction<'_>, run_id: &str) -> Result<Value> {
    c::get(tx, run_id)?;
    let mut q = tx
        .prepare("SELECT body FROM dev_team_defects WHERE run_id=?1 ORDER BY id")
        .map_err(sql)?;
    let mut rows = Vec::new();
    for row in q
        .query_map([run_id], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        rows.push(
            serde_json::from_str::<Value>(&row.map_err(sql)?)
                .map_err(|_| "team_invalid_stored_data")?,
        );
    }
    Ok(json!({"defects":rows}))
}
pub(super) fn report_defect(
    tx: &Transaction<'_>,
    run_id: &str,
    package_hash: &str,
    summary: &str,
    reproduction: &str,
    expected: &str,
    actual: &str,
) -> Result<Value> {
    let run = c::get(tx, run_id)?;
    super::run_types::hash(package_hash)?;
    for value in [summary, reproduction, expected, actual] {
        text(value, 8000, true)?;
    }
    if !run.delivered() {
        return Err("team_defect_delivery_not_accepted".into());
    }
    let evidence = run.evidence.last().ok_or("team_evidence_missing")?;
    let proof = c::evidence(tx, run_id, evidence)?;
    if proof["delivery"]["package_hash"] != package_hash {
        return Err("team_stale_delivery".into());
    }
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM dev_team_defects WHERE run_id=?1",
            [run_id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if count >= 100 {
        return Err("team_defect_limit".into());
    }
    let id = crate::store::gen_id("defect-");
    let body = json!({"defectId":id,"runId":run_id,"packageHash":package_hash,"candidateHash":run.candidate_hash,"planHash":quality::fingerprint(&run.plan)?,"summary":summary,"reproduction":reproduction,"expected":expected,"actual":actual,"actor":"desktop-user","status":"reported"});
    tx.execute(
        "INSERT INTO dev_team_defects(id,run_id,body) VALUES(?1,?2,?3)",
        params![id, run_id, body.to_string()],
    )
    .map_err(sql)?;
    Ok(body)
}

pub(super) fn restore(tx: &Transaction<'_>, run_id: &str, expected: u64) -> Result<Value> {
    let mut run = c::get(tx, run_id)?;
    control(&run, expected)?;
    let count:i64=tx.query_row("SELECT COUNT(*) FROM dev_team_runs WHERE id NOT IN (SELECT run_id FROM dev_team_run_archive)",[],|r|r.get(0)).map_err(sql)?;
    if count >= 100 {
        return Err("team_run_limit".into());
    }
    tx.execute("DELETE FROM dev_team_run_archive WHERE run_id=?1", [run_id])
        .map_err(sql)?;
    save(tx, &mut run, "run_restored", json!({}))
}
