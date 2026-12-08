//! Conversation-bound, durable intake. Models cannot issue technical completion receipts.
use super::{
    candidates::transaction,
    operator::Goal,
    quality,
    repository::Repository,
    types::{self, Capability, Member, Request, RoleRef, Team},
    Result,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Intake {
    pub version: u32,
    pub goal_id: String,
    pub session_id: String,
    pub source_path: String,
    pub requirement: String,
    pub completion_policy: String,
}
pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS dev_team_autonomous(operation_id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,goal_id TEXT NOT NULL UNIQUE,session_id TEXT NOT NULL,body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS dev_team_auto_outbox(id TEXT PRIMARY KEY,session_id TEXT NOT NULL,role TEXT NOT NULL,body TEXT NOT NULL,delivered INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS dev_team_integrations(run_id TEXT NOT NULL,package_hash TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run_id,package_hash));
        PRAGMA user_version=5;").map_err(|e|e.to_string())
}
pub(super) fn for_goal(tx: &Transaction<'_>, goal_id: &str) -> Result<Option<Intake>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_autonomous WHERE goal_id=?1",
            [goal_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    raw.map(|s| {
        let value: Intake =
            serde_json::from_str(&s).map_err(|_| "team_autonomous_record_invalid")?;
        if value.version != 1
            || value.completion_policy != "automated-v1"
            || value.goal_id != goal_id
        {
            return Err("team_autonomous_record_invalid".into());
        }
        Ok(value)
    })
    .transpose()
}
pub(super) fn for_run(tx: &Transaction<'_>, run_id: &str) -> Result<Option<Intake>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_run_origins WHERE run_id=?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match raw {
        None => Ok(None),
        Some(s) => {
            let origin: super::candidates::Origin =
                serde_json::from_str(&s).map_err(|_| "team_run_origin_invalid")?;
            let intake = for_goal(tx, &origin.goal_id)?;
            if let Some(value) = &intake {
                let goal =
                    super::operator::get_goal_revision(tx, &value.goal_id, origin.goal_revision)?;
                if goal.requirement
                    != super::amendments::requirement_at(tx, value, origin.goal_revision)?
                {
                    return Err("team_autonomous_goal_frozen".into());
                }
            }
            Ok(intake)
        }
    }
}
fn default_team() -> Team {
    Team {
        team_id: "autonomous-default-v1".into(),
        revision: 0,
        name: "自动交付".into(),
        brief: "系统自动准备的开发、独立测试与审查配置".into(),
        archived: false,
        members: [
            (
                "developer",
                "开发",
                "backend",
                vec![Capability::Analyze, Capability::EditCandidate],
            ),
            (
                "tester",
                "独立测试",
                "test",
                vec![Capability::Analyze, Capability::Verify],
            ),
            (
                "reviewer",
                "独立审查",
                "review",
                vec![Capability::Analyze, Capability::Review],
            ),
        ]
        .into_iter()
        .map(|(id, name, role, capabilities)| Member {
            member_id: id.into(),
            name: name.into(),
            role_ref: RoleRef {
                role_id: format!("builtin-{role}"),
                revision: 1,
            },
            client: "chatgpt".into(),
            model_preference: String::new(),
            capabilities,
            owned_paths: vec![".".into()],
            accepting_tasks: true,
        })
        .collect(),
    }
}
pub(super) fn submit(repo: &mut Repository, request: &Request) -> Result<Value> {
    let Request::SubmitAutonomousGoal {
        operation_id,
        session_id,
        source_path,
        requirement,
    } = request
    else {
        return Err("team_autonomous_request".into());
    };
    types::id(operation_id)?;
    types::text(session_id, 200, true)?;
    types::text(requirement, 20_000, true)?;
    types::text(source_path, 2000, true)?;
    if !std::path::Path::new(source_path).is_absolute() {
        return Err("team_project_absolute_path_required".into());
    }
    let fingerprint = quality::fingerprint(request)?;
    let old: Option<(String, String)> = repo
        .connection
        .query_row(
            "SELECT fingerprint,body FROM dev_team_autonomous WHERE operation_id=?1",
            [operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some((prior, body)) = old {
        if prior != fingerprint {
            return Err("team_operation_reused".into());
        }
        let intake: Intake =
            serde_json::from_str(&body).map_err(|_| "team_autonomous_record_invalid")?;
        prepare(repo, &intake)?;
        return transaction(repo, |tx| snapshot(tx, &intake));
    }
    let key = &quality::fingerprint(&json!({"operation":operation_id,"session":session_id}))?[..32];
    let goal_id = format!("auto-{key}");
    // Bind the physical input once. A subsequently redirected directory alias is not a new target.
    super::workspace::scan(std::path::Path::new(source_path))?;
    let physical = std::fs::canonicalize(source_path)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let intake = Intake {
        version: 1,
        goal_id: goal_id.clone(),
        session_id: session_id.clone(),
        source_path: physical,
        requirement: requirement.clone(),
        completion_policy: "automated-v1".into(),
    };
    let intake = transaction(repo, |tx| {
        if let Some(old) = tx
            .query_row(
                "SELECT fingerprint FROM dev_team_autonomous WHERE operation_id=?1",
                [operation_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
        {
            if old != fingerprint {
                return Err("team_operation_reused".into());
            }
            return for_goal(tx, &goal_id)?.ok_or_else(|| "team_autonomous_record_invalid".into());
        }
        let used:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM dev_team_operations WHERE id=?1 UNION ALL SELECT 1 FROM dev_team_file_jobs WHERE operation_id=?1)",[operation_id],|r|r.get(0)).map_err(|e|e.to_string())?;
        if used {
            return Err("team_operation_reused".into());
        }
        tx.execute("INSERT INTO dev_team_autonomous(operation_id,fingerprint,goal_id,session_id,body) VALUES(?1,?2,?3,?4,?5)",params![operation_id,fingerprint,goal_id,session_id,serde_json::to_string(&intake).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?;
        Ok(intake.clone())
    })?;
    prepare(repo, &intake)?;
    transaction(repo, |tx| snapshot(tx, &intake))
}
pub(super) fn prepare(repo: &mut Repository, intake: &Intake) -> Result<()> {
    if !transaction(repo, |tx| super::native_service::get(tx, &intake.goal_id))?.is_null() {
        return Ok(());
    }
    let project_id = format!("{}-project", intake.goal_id);
    repo.execute(Request::ImportProject {
        operation_id: format!("{}-import", intake.goal_id),
        project_id: project_id.clone(),
        name: "自动任务输入".into(),
        source_path: intake.source_path.clone(),
    })?;
    repo.execute(Request::SaveTeam {
        operation_id: "autonomous-default-team-v1".into(),
        team: default_team(),
    })?;
    transaction(repo, |tx| {
        // Commit goal + native queue + user message together. Preparing the copy is recoverable.
        if !super::native_service::get(tx, &intake.goal_id)?.is_null() {
            return Ok(());
        }
        let goal = Goal {
            goal_id: intake.goal_id.clone(),
            revision: 0,
            title: intake.requirement.chars().take(35).collect(),
            requirement: intake.requirement.clone(),
            project_id,
            team_id: "autonomous-default-v1".into(),
            team_revision: 1,
            max_attempts: 12,
            max_reworks: 2,
            max_duration_ms: 30 * 60 * 1000,
        };
        super::operator::save_goal(tx, &goal)?;
        super::native_service::queue(tx, &intake.goal_id, 1)?;
        event(
            tx,
            &format!("{}-input", intake.goal_id),
            &intake.session_id,
            "user",
            &intake.requirement,
        )?;
        let job = super::native_service::get(tx, &intake.goal_id)?;
        let job = serde_json::from_value(job).map_err(|_| "team_execution_record_invalid")?;
        job_event(tx, &job)
    })
}
pub(super) fn event(
    tx: &Transaction<'_>,
    id: &str,
    session: &str,
    role: &str,
    body: &str,
) -> Result<()> {
    tx.execute("INSERT INTO dev_team_auto_outbox(id,session_id,role,body) VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO NOTHING",params![id,session,role,body]).map_err(|e|e.to_string())?;
    Ok(())
}
pub(super) fn job_event(tx: &Transaction<'_>, job: &super::native_service::Job) -> Result<()> {
    let Some(intake) = for_goal(tx, &job.goal.goal_id)? else {
        return Ok(());
    };
    let body = if job.status == "completed" {
        let run = super::controller::get(tx, job.run_id.as_deref().ok_or("team_run_missing")?)?;
        if run.delivery_status != "automated" {
            return Ok(());
        }
        let p = run
            .pending_delivery
            .as_ref()
            .ok_or("team_delivery_missing")?;
        let package = super::delivery::record_matches(tx, &run, &p.package_hash)?;
        format!("已完成需求，源码已集成到 {}。\n\n{}\n\n需求检查、独立审查、干净副本及集成后检查已通过。成果包：[打开成果包]({})\n\n自动技术验收完成；业务签收未代替用户确认。",intake.source_path,package.instructions,package.path)
    } else {
        format!(
            "自动任务：{}{}",
            job.message,
            job.question
                .as_ref()
                .map(|q| format!("\n\n需要补充：{q}"))
                .unwrap_or_default()
        )
    };
    let id = quality::fingerprint(&json!([intake.goal_id, job.status, job.phase, body]))?;
    event(tx, &id, &intake.session_id, "assistant", &body)
}
pub(super) fn snapshot(tx: &Transaction<'_>, intake: &Intake) -> Result<Value> {
    let job = super::native_service::get(tx, &intake.goal_id)?;
    let run = match job["runId"].as_str() {
        Some(id) => {
            let r = super::controller::get(tx, id)?;
            let tasks=r.tasks.iter().map(|task|json!({"id":task.definition.id,"label":task.definition.instructions.lines().next().unwrap_or(&task.definition.id).chars().take(160).collect::<String>(),"status":task.status,"dependsOn":task.definition.depends_on,"requirementIds":task.definition.requirement_ids})).collect::<Vec<_>>();
            json!({"runId":r.run_id,"status":r.status,"controlRevision":r.control_revision,"pauseRequested":r.pause_requested,"deliveryStatus":r.delivery_status,"pendingDelivery":r.pending_delivery,"planRevision":super::candidates::origin(tx,id)?.goal_revision,"tasks":tasks})
        }
        None => Value::Null,
    };
    let operation: String = tx
        .query_row(
            "SELECT operation_id FROM dev_team_autonomous WHERE goal_id=?1",
            [&intake.goal_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let requested = if job.is_null() {
        1
    } else {
        super::operator::get_goal(tx, &intake.goal_id)?.revision
    };
    let applied = job["goal"]["revision"].as_u64().unwrap_or(1);
    Ok(
        json!({"operationId":operation,"goalId":intake.goal_id,"sessionId":intake.session_id,"completionPolicy":intake.completion_policy,"requirementRevision":requested,"activeRequirementRevision":applied,"pendingRevision":requested>applied,"requirementHistory":super::amendments::history_tx(tx,&intake.goal_id)?,"execution":job,"run":run}),
    )
}
pub(super) fn list(tx: &Transaction<'_>, session: &str) -> Result<Value> {
    types::text(session, 200, true)?;
    let mut q = tx
        .prepare(
            "SELECT body FROM dev_team_autonomous WHERE session_id=?1 ORDER BY rowid DESC LIMIT 30",
        )
        .map_err(|e| e.to_string())?;
    let mut goals = Vec::new();
    for row in q
        .query_map([session], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
    {
        let intake = serde_json::from_str(&row.map_err(|e| e.to_string())?)
            .map_err(|_| "team_autonomous_record_invalid")?;
        goals.push(snapshot(tx, &intake)?);
    }
    Ok(json!({"goals":goals}))
}

pub(super) fn pending(repo: &mut Repository) -> Result<Vec<Intake>> {
    let mut q = repo
        .connection
        .prepare("SELECT body FROM dev_team_autonomous ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let result = q
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .map(|r| {
            serde_json::from_str(&r.map_err(|e| e.to_string())?)
                .map_err(|_| "team_autonomous_record_invalid".into())
        })
        .collect();
    result
}

pub(super) fn control(
    tx: &Transaction<'_>,
    session: &str,
    goal: &str,
    control: &super::run_types::RunControl,
) -> Result<Value> {
    use super::run_types::{RunControl, RunStatus};
    let intake = for_goal(tx, goal)?.ok_or("team_autonomous_record_missing")?;
    if intake.session_id != session {
        return Err("team_autonomous_session_mismatch".into());
    }
    let mut job: super::native_service::Job =
        serde_json::from_value(super::native_service::get(tx, goal)?)
            .map_err(|_| "team_execution_record_invalid")?;
    if *control == RunControl::Resume
        && super::operator::get_goal(tx, goal)?.revision > job.goal.revision
        && !matches!(job.status.as_str(), "cancelled" | "stopping" | "completed")
    {
        job.status = "queued".into();
        job.phase = "revision_pending".into();
        job.message = "正在恢复补充要求的收束与重新规划".into();
        super::native_service::save(tx, &job)?;
        job_event(tx, &job)?;
        return serde_json::to_value(job).map_err(|e| e.to_string());
    }
    if job.run_id.is_none()
        && *control == RunControl::Resume
        && job.status == "blocked"
        && job.question.is_none()
    {
        job.status = "queued".into();
        job.phase = "preflight".into();
        job.message = "重新检查执行环境，保留原预算".into();
        super::native_service::save(tx, &job)?;
        job_event(tx, &job)?;
        return serde_json::to_value(job).map_err(|e| e.to_string());
    }
    if let Some(id) = &job.run_id {
        let run = super::controller::get(tx, id)?;
        if run.delivered() || run.status == RunStatus::Cancelled {
            return Err("team_invalid_run_control".into());
        }
        if *control == RunControl::Stop && run.status == RunStatus::Completed {
            return super::native_service::stop_goal_as(
                tx,
                goal,
                job.goal.revision,
                "conversation-user",
            );
        }
        if let Some(value) =
            super::native_service::queue_control(tx, id, run.control_revision, control)?
        {
            return Ok(value);
        }
        let value = super::controller::control_intent(tx, id, run.control_revision, control)?;
        if *control == RunControl::Stop {
            job.status = "stopping".into();
            job.message = "正在停止并核对后台进程".into();
            super::native_service::save(tx, &job)?;
            job_event(tx, &job)?;
        }
        return Ok(value);
    }
    if *control != RunControl::Stop
        || !matches!(job.status.as_str(), "queued" | "running" | "stopping")
    {
        return Err("team_invalid_run_control".into());
    }
    job.status = "stopping".into();
    job.phase = "stopping".into();
    job.message = "正在停止并核对后台进程".into();
    super::native_service::save(tx, &job)?;
    job_event(tx, &job)?;
    serde_json::to_value(job).map_err(|e| e.to_string())
}

pub(super) fn publish(repo: &mut Repository, store: &crate::store::Store) -> Result<()> {
    let rows = {
        let mut q=repo.connection.prepare("SELECT id,session_id,role,body FROM dev_team_auto_outbox WHERE delivered=0 ORDER BY rowid LIMIT 50").map_err(|e|e.to_string())?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    for (id, session, role, body) in rows {
        let stamp = format!("<!-- linger-auto-event:{id} -->");
        if !store.knows_session(&session) {
            repo.connection
                .execute(
                    "UPDATE dev_team_auto_outbox SET delivered=-1 WHERE id=?1",
                    [id],
                )
                .map_err(|e| e.to_string())?;
            continue;
        }
        store.op_append_message_unless(
            &session,
            role,
            format!("{body}\n\n{stamp}"),
            false,
            |messages, _| messages.iter().any(|m| m.body.contains(&stamp)),
        )?;
        repo.connection
            .execute(
                "UPDATE dev_team_auto_outbox SET delivered=1 WHERE id=?1",
                [id],
            )
            .map_err(|e| e.to_string())?;
        crate::bridge::request_state_push();
    }
    Ok(())
}
