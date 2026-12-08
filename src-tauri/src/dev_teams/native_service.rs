//! User-started, single-owner native team execution. No worker exists while disabled.
use super::{candidates::transaction, operator::Goal, repository::Repository, types::Team, Result};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
};
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Job {
    #[serde(default)]
    pub question: Option<String>,
    pub goal: Goal,
    pub team: Team,
    pub status: String,
    pub phase: String,
    pub model_calls: u32,
    pub run_id: Option<String>,
    pub message: String,
    pub started_at_ms: u64,
}
pub(super) fn get(tx: &Transaction<'_>, id: &str) -> Result<Value> {
    super::types::id(id)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_goal_execution WHERE goal_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    raw.map(|s| serde_json::from_str(&s).map_err(|_| "team_execution_record_invalid".into()))
        .unwrap_or(Ok(Value::Null))
}
pub(super) fn stop_goal(tx: &Transaction<'_>, id: &str, revision: u64) -> Result<Value> {
    stop_goal_as(tx, id, revision, "desktop-user")
}
pub(super) fn stop_goal_as(
    tx: &Transaction<'_>,
    id: &str,
    revision: u64,
    actor: &str,
) -> Result<Value> {
    let mut job: Job =
        serde_json::from_value(get(tx, id)?).map_err(|_| "team_execution_record_invalid")?;
    if job.goal.revision != revision {
        return Err("team_revision_conflict".into());
    }
    if let Some(id) = &job.run_id {
        let mut run = super::controller::get(tx, id)?;
        if run.status != super::run_types::RunStatus::Completed || run.delivered() {
            return Err("team_stop_from_run_board".into());
        }
        run.pause_requested = true;
        run.blocked_reason = Some("finalization_stop_requested".into());
        run.control_revision = run
            .control_revision
            .checked_add(1)
            .ok_or("team_revision_limit")?;
        super::controller::save(
            tx,
            &mut run,
            "finalization_stop_requested",
            serde_json::json!({"actor":actor}),
        )?;
    }
    job.status = "stopping".into();
    job.message = "正在停止原生任务并等待写入收束".into();
    save(tx, &job)?;
    serde_json::to_value(job).map_err(|e| e.to_string())
}
pub(super) fn for_run(tx: &Transaction<'_>, id: &str) -> Result<Value> {
    super::types::id(id)?;
    let mut query = tx
        .prepare("SELECT body FROM dev_team_goal_execution")
        .map_err(|e| e.to_string())?;
    for raw in query
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
    {
        let job: Job = serde_json::from_str(&raw.map_err(|e| e.to_string())?)
            .map_err(|_| "team_execution_record_invalid")?;
        if job.run_id.as_deref() == Some(id) {
            return serde_json::to_value(job).map_err(|e| e.to_string());
        }
    }
    Ok(Value::Null)
}
pub(super) fn queue(tx: &Transaction<'_>, id: &str, revision: u64) -> Result<Value> {
    let goal = super::operator::get_goal(tx, id)?;
    if goal.revision != revision {
        return Err("team_revision_conflict".into());
    }
    let old = get(tx, id)?;
    if !old.is_null() {
        let existing: Job =
            serde_json::from_value(old).map_err(|_| "team_execution_record_invalid")?;
        if existing.goal.revision == revision {
            return serde_json::to_value(existing).map_err(|e| e.to_string());
        }
        if existing.run_id.is_some() || existing.goal.revision == revision {
            return Err("team_goal_execution_exists".into());
        }
    }
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_templates WHERE id=?1 AND revision=?2",
            params![
                goal.team_id,
                i64::try_from(goal.team_revision).map_err(|_| "team_invalid_revision")?
            ],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let team: Team = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
    if team.archived {
        return Err("team_template_archived".into());
    }
    for cap in [
        super::types::Capability::EditCandidate,
        super::types::Capability::Verify,
        super::types::Capability::Review,
    ] {
        if !team
            .members
            .iter()
            .any(|m| m.accepting_tasks && m.capabilities.contains(&cap))
        {
            return Err("team_quality_role_missing".into());
        }
    }
    if !team.members.iter().any(|m| {
        m.accepting_tasks
            && m.capabilities.contains(&super::types::Capability::Verify)
            && !m.capabilities.iter().any(|c| {
                matches!(
                    c,
                    super::types::Capability::EditCandidate | super::types::Capability::Integrate
                )
            })
    }) {
        return Err("team_independent_tester_missing".into());
    }
    let job = Job {
        question: None,
        goal,
        team,
        status: "queued".into(),
        phase: "preflight".into(),
        model_calls: 0,
        run_id: None,
        message: "检查本机原生引擎与执行权限".into(),
        started_at_ms: crate::store::now_ms() as u64,
    };
    save(tx, &job)?;
    serde_json::to_value(job).map_err(|e| e.to_string())
}
pub(super) fn queue_control(
    tx: &Transaction<'_>,
    id: &str,
    revision: u64,
    control: &super::run_types::RunControl,
) -> Result<Option<Value>> {
    use super::run_types::RunControl;
    if !matches!(control, RunControl::Start | RunControl::Resume) {
        return Ok(None);
    }
    let run = super::controller::get(tx, id)?;
    if run.control_revision != revision {
        return Err("team_control_conflict".into());
    }
    let mut query = tx
        .prepare("SELECT goal_id,body FROM dev_team_goal_execution")
        .map_err(|e| e.to_string())?;
    let mut goal = None;
    for row in query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
    {
        let (key, raw) = row.map_err(|e| e.to_string())?;
        let job: Job = serde_json::from_str(&raw).map_err(|_| "team_execution_record_invalid")?;
        if job.run_id.as_deref() == Some(id) {
            goal = Some(key);
            break;
        }
    }
    let Some(goal) = goal else { return Ok(None) };
    if (*control == RunControl::Start && run.status != super::run_types::RunStatus::Prepared)
        || (*control == RunControl::Resume && !run.pause_requested)
    {
        return Err("team_invalid_run_control".into());
    }
    let intent = serde_json::json!({"control":control,"controlRevision":revision});
    tx.execute("INSERT INTO dev_team_native_controls(run_id,body) VALUES(?1,?2) ON CONFLICT(run_id) DO UPDATE SET body=excluded.body",params![id,intent.to_string()]).map_err(|e|e.to_string())?;
    let mut value = serde_json::to_value(run).map_err(|e| e.to_string())?;
    value["nativeControlGoalId"] = serde_json::json!(goal);
    Ok(Some(value))
}
pub(super) fn save(tx: &Transaction<'_>, job: &Job) -> Result<()> {
    let previous = get(tx, &job.goal.goal_id)?;
    if previous["status"] == "stopping" && !matches!(job.status.as_str(), "stopping" | "cancelled")
    {
        return Err("team_execution_stopped".into());
    }
    tx.execute("INSERT INTO dev_team_goal_execution(goal_id,body) VALUES(?1,?2) ON CONFLICT(goal_id) DO UPDATE SET body=excluded.body",params![job.goal.goal_id,serde_json::to_string(job).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?;
    Ok(())
}
pub(super) fn update(
    repo: &mut Repository,
    job: &mut Job,
    phase: &str,
    message: &str,
) -> Result<()> {
    job.phase = phase.into();
    job.message = message.chars().take(4000).collect();
    transaction(repo, |tx| {
        if get(tx, &job.goal.goal_id)?["status"] == "stopping"
            && !matches!(job.status.as_str(), "stopping" | "cancelled")
        {
            return Ok(());
        }
        save(tx, job)?;
        super::autonomous::job_event(tx, job)
    })
}
pub(super) fn execute(path: &Path, id: &str, stop: Arc<AtomicBool>) -> Result<()> {
    let mut repo = Repository::open(path)?;
    let mut job: Job = serde_json::from_value(transaction(&mut repo, |tx| get(tx, id))?)
        .map_err(|_| "team_execution_record_invalid")?;
    if job.run_id.is_none()
        && !matches!(job.status.as_str(), "stopping" | "cancelled")
        && super::amendments::requested(super::amendments::ensure_goal_current(
            &mut repo, &job.goal,
        ))?
    {
        super::amendments::checkpoint(&mut repo, &mut job, None)?;
    }
    let result = run(&mut repo, path, &mut job, &stop);
    if let Err(e) = &result {
        if let Some(question) = e.strip_prefix("team_planning_needs_input:") {
            job.question = Some(question.chars().take(2000).collect());
        }
        let stopped = e == "team_execution_stopped";
        if stopped {
            if let Some(id) = &job.run_id {
                let _ = transaction(&mut repo, |tx| {
                    super::controller::cancel_finalization(tx, id)
                });
            }
        }
        job.status = if stopped { "cancelled" } else { "blocked" }.into();
        let _ = update(
            &mut repo,
            &mut job,
            if stopped { "cancelled" } else { "blocked" },
            e,
        );
    }
    result
}
fn run(
    _repo: &mut Repository,
    _path: &Path,
    _job: &mut Job,
    _stop: &Arc<AtomicBool>,
) -> Result<()> {
    super::native_engine::execute(_repo, _path, _job, _stop)
}
