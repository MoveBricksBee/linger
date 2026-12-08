//! Append-only requirement versions and checkpointed replacement runs.
use super::{
    autonomous,
    candidates::{self, transaction},
    controller as c,
    native_service::{self, Job},
    operator::{self, Goal},
    quality,
    repository::Repository,
    run_types::*,
    types::{self, Request},
    workspace, Result,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
fn sql_revision(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| "team_revision_limit".into())
}
pub(super) const PENDING: &str = "team_requirement_revision_pending";
pub(super) fn requested(result: Result<()>) -> Result<bool> {
    match result {
        Ok(()) => Ok(false),
        Err(e) if e == PENDING => Ok(true),
        Err(e) => Err(e),
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Seed {
    pub parent_run_id: Option<String>,
    pub path: String,
    pub tree_hash: String,
    pub attempts_used: u32,
    pub reworks_used: u32,
}
pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS dev_team_requirement_revisions(goal_id TEXT NOT NULL,revision INTEGER NOT NULL,supplement TEXT NOT NULL,requirement TEXT NOT NULL,operation_id TEXT NOT NULL UNIQUE,PRIMARY KEY(goal_id,revision));
        CREATE TABLE IF NOT EXISTS dev_team_replan_seeds(goal_id TEXT NOT NULL,revision INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(goal_id,revision));PRAGMA user_version=6;").map_err(|e|e.to_string())
}
pub(super) fn requirement_at(
    tx: &Transaction<'_>,
    intake: &autonomous::Intake,
    revision: u64,
) -> Result<String> {
    if revision == 1 {
        return Ok(intake.requirement.clone());
    }
    tx.query_row(
        "SELECT requirement FROM dev_team_requirement_revisions WHERE goal_id=?1 AND revision=?2",
        params![intake.goal_id, sql_revision(revision)?],
        |r| r.get(0),
    )
    .map_err(|_| "team_requirement_revision_missing".into())
}
pub(super) fn ensure_goal_current(repo: &mut Repository, goal: &Goal) -> Result<()> {
    transaction(repo, |tx| {
        if autonomous::for_goal(tx, &goal.goal_id)?.is_some()
            && operator::get_goal(tx, &goal.goal_id)?.revision != goal.revision
        {
            return Err(PENDING.into());
        }
        Ok(())
    })
}
pub(super) fn ensure_run_current(tx: &Transaction<'_>, run_id: &str) -> Result<()> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_run_origins WHERE run_id=?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(raw) = raw {
        let origin: candidates::Origin =
            serde_json::from_str(&raw).map_err(|_| "team_run_origin_invalid")?;
        if autonomous::for_goal(tx, &origin.goal_id)?.is_some()
            && operator::get_goal(tx, &origin.goal_id)?.revision != origin.goal_revision
        {
            return Err(PENDING.into());
        }
    }
    Ok(())
}
pub(super) fn history_tx(tx: &Transaction<'_>, id: &str) -> Result<Value> {
    let Some(intake) = autonomous::for_goal(tx, id)? else {
        return Ok(json!([]));
    };
    let mut rows = vec![json!({"revision":1,"text":intake.requirement})];
    let mut query=tx.prepare("SELECT revision,supplement,operation_id FROM dev_team_requirement_revisions WHERE goal_id=?1 ORDER BY revision").map_err(|e|e.to_string())?;
    for row in query
        .query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
    {
        let (revision, text, operation) = row.map_err(|e| e.to_string())?;
        rows.push(json!({"revision":revision,"text":text,"operationId":operation}));
    }
    Ok(json!(rows))
}
pub(super) fn history(repo: &mut Repository, id: &str) -> Result<Value> {
    transaction(repo, |tx| history_tx(tx, id))
}
pub(super) fn seed(repo: &mut Repository, goal: &Goal) -> Result<Option<Seed>> {
    transaction(repo, |tx| seed_tx(tx, &goal.goal_id, goal.revision))
}
fn seed_tx(tx: &Transaction<'_>, id: &str, revision: u64) -> Result<Option<Seed>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_replan_seeds WHERE goal_id=?1 AND revision=?2",
            params![id, sql_revision(revision)?],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    raw.map(|s| serde_json::from_str(&s).map_err(|_| "team_replan_seed_invalid".into()))
        .transpose()
}
pub(super) fn submit(tx: &Transaction<'_>, request: &Request) -> Result<Value> {
    let Request::AmendAutonomousGoal {
        operation_id,
        session_id,
        goal_id,
        expected_requirement_revision,
        supplement,
    } = request
    else {
        return Err("team_amendment_invalid".into());
    };
    types::text(supplement, 8000, true)?;
    let intake = autonomous::for_goal(tx, goal_id)?.ok_or("team_autonomous_record_missing")?;
    if intake.session_id != *session_id {
        return Err("team_autonomous_session_mismatch".into());
    }
    let mut goal = operator::get_goal(tx, goal_id)?;
    if goal.revision != *expected_requirement_revision {
        return Err("team_requirement_revision_conflict".into());
    }
    if goal.revision >= 32 {
        return Err("team_requirement_revision_limit".into());
    }
    let mut job: Job = serde_json::from_value(native_service::get(tx, goal_id)?)
        .map_err(|_| "team_execution_record_invalid")?;
    if matches!(job.status.as_str(), "completed" | "cancelled" | "stopping") {
        return Err("team_amendment_not_active".into());
    }
    if let Some(id) = &job.run_id {
        let mut run = c::get(tx, id)?;
        if run.delivered()
            || matches!(run.status, RunStatus::Cancelled | RunStatus::Stopping)
            || run.blocked_reason.as_deref() == Some("finalization_stop_requested")
        {
            return Err("team_amendment_not_active".into());
        }
        run.pause_requested = true;
        run.control_revision = run
            .control_revision
            .checked_add(1)
            .ok_or("team_revision_limit")?;
        c::save(
            tx,
            &mut run,
            "requirement_update_requested",
            json!({"actor":"conversation-user","nextRequirementRevision":goal.revision+1}),
        )?;
    }
    goal.revision += 1;
    goal.requirement.push_str("\n\n");
    goal.requirement.push_str(supplement.trim());
    types::text(&goal.requirement, 20000, true)?;
    tx.execute(
        "INSERT INTO dev_team_goals(id,revision,body) VALUES(?1,?2,?3)",
        params![
            goal_id,
            sql_revision(goal.revision)?,
            serde_json::to_string(&goal).map_err(|e| e.to_string())?
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("INSERT INTO dev_team_requirement_revisions(goal_id,revision,supplement,requirement,operation_id) VALUES(?1,?2,?3,?4,?5)",params![goal_id,sql_revision(goal.revision)?,supplement.trim(),goal.requirement,operation_id]).map_err(|e|e.to_string())?;
    autonomous::event(
        tx,
        &format!("{goal_id}-requirement-{}", goal.revision),
        session_id,
        "user",
        supplement.trim(),
    )?;
    job.phase = "revision_pending".into();
    job.message = format!(
        "补充要求已保存为第 {} 版，正在收束当前执行并重新规划",
        goal.revision
    );
    if job.status == "blocked" {
        job.status = "queued".into();
    }
    native_service::save(tx, &job)?;
    autonomous::job_event(tx, &job)?;
    autonomous::snapshot(tx, &intake)
}
/// Called only after owned native/quality jobs drain, with the execution lease retained.
pub(super) fn checkpoint(
    repo: &mut Repository,
    job: &mut Job,
    host: Option<&c::HostToken>,
) -> Result<()> {
    let latest = transaction(repo, |tx| operator::get_goal(tx, &job.goal.goal_id))?;
    if latest.revision == job.goal.revision {
        return Ok(());
    }
    let mut seed = seed(repo, &job.goal)?;
    let mut old_run = None;
    if let Some(id) = &job.run_id {
        let host = host.ok_or("team_replan_drain_required")?;
        let run = transaction(repo, |tx| c::get(tx, id))?;
        if run.delivered() || run.blocked_reason.as_deref() == Some("finalization_stop_requested") {
            return Err("team_execution_stopped".into());
        }
        super::integration::rollback_for_revision(repo, &run)?;
        let active = candidates::active_path(repo, &run)?;
        let actual = workspace::scan(&active)?;
        if !actual.excluded.is_empty() {
            return Err("team_candidate_reserved_files".into());
        }
        let root = repo.data_root.join("candidate-snapshots");
        let name = format!(
            "replan-{}-{}",
            &quality::fingerprint(id)?[..20],
            &actual.tree_hash[..24]
        );
        let path = root.join(&name);
        if path.exists() {
            if workspace::verify_published(&path)?.tree_hash != actual.tree_hash {
                return Err("team_replan_seed_invalid".into());
            }
        } else {
            workspace::publish_copy(&active, &root, &name)?;
        }
        seed = Some(Seed {
            parent_run_id: Some(id.clone()),
            path: path.to_string_lossy().into_owned(),
            tree_hash: actual.tree_hash.clone(),
            attempts_used: run.attempts_used.max(job.model_calls),
            reworks_used: run.reworks_used,
        });
        old_run = Some((run, actual.tree_hash, host));
    }
    let mut next = job.clone();
    transaction(repo, |tx| {
        let current: Job = serde_json::from_value(native_service::get(tx, &job.goal.goal_id)?)
            .map_err(|_| "team_execution_record_invalid")?;
        if matches!(current.status.as_str(), "stopping" | "cancelled") {
            return Err("team_execution_stopped".into());
        }
        let latest = operator::get_goal(tx, &job.goal.goal_id)?;
        if let Some((run, hash, host)) = &old_run {
            c::supersede_after_drain(
                tx,
                host,
                &run.run_id,
                hash,
                crate::store::now_ms().max(0) as u64,
            )?;
        }
        if let Some(seed) = &seed {
            tx.execute("INSERT INTO dev_team_replan_seeds(goal_id,revision,body) VALUES(?1,?2,?3) ON CONFLICT(goal_id,revision) DO NOTHING",params![latest.goal_id,sql_revision(latest.revision)?,serde_json::to_string(seed).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?;
            next.model_calls = next.model_calls.max(seed.attempts_used);
        }
        next.goal = latest;
        next.run_id = None;
        next.question = None;
        next.status = "queued".into();
        next.phase = "replanning".into();
        next.message = format!(
            "正在为第 {} 版需求重新规划，已有代码和累计预算已保留",
            next.goal.revision
        );
        native_service::save(tx, &next)?;
        autonomous::job_event(tx, &next)
    })?;
    *job = next;
    Ok(())
}
