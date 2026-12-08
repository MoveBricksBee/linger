use super::{types::*, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const APPLICATION_ID: i64 = 0x4c544d31;
pub struct Repository {
    pub(super) connection: Connection,
    pub(super) data_root: PathBuf,
}
fn sql(error: rusqlite::Error) -> String {
    format!("team_storage: {error}")
}
fn revision(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| "team_revision_limit".into())
}

fn decode<T: serde::de::DeserializeOwned>(raw: String) -> Result<T> {
    serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data".into())
}
fn role_summary(role: Role) -> Value {
    json!({"roleId":role.role_id,"revision":role.revision,"name":role.name,"description":role.description,"taskKinds":role.task_kinds,"capabilities":role.capabilities,"lifecycle":role.lifecycle,"builtin":role.builtin})
}
fn team_summary(team: Team) -> Value {
    json!({"teamId":team.team_id,"revision":team.revision,"name":team.name,"memberCount":team.members.len(),"archived":team.archived})
}
fn latest_role(tx: &Transaction<'_>, key: &str) -> Result<Option<Role>> {
    tx.query_row(
        "SELECT body FROM dev_team_roles WHERE id=?1 ORDER BY revision DESC LIMIT 1",
        [key],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)?
    .map(decode)
    .transpose()
}
fn exact_role(tx: &Transaction<'_>, reference: &RoleRef) -> Result<Role> {
    let raw = tx
        .query_row(
            "SELECT body FROM dev_team_roles WHERE id=?1 AND revision=?2",
            params![reference.role_id, revision(reference.revision)?],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_role_missing")?;
    decode(raw)
}
fn latest_team(tx: &Transaction<'_>, key: &str) -> Result<Option<Team>> {
    tx.query_row(
        "SELECT body FROM dev_team_templates WHERE id=?1 ORDER BY revision DESC LIMIT 1",
        [key],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)?
    .map(decode)
    .transpose()
}
fn put_role(tx: &Transaction<'_>, role: &Role) -> Result<Value> {
    let raw = serde_json::to_string(role).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO dev_team_roles(id,revision,body) VALUES(?1,?2,?3)",
        params![role.role_id, revision(role.revision)?, raw],
    )
    .map_err(sql)?;
    Ok(json!(role))
}
fn put_team(tx: &Transaction<'_>, team: &Team) -> Result<Value> {
    let raw = serde_json::to_string(team).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO dev_team_templates(id,revision,body) VALUES(?1,?2,?3)",
        params![team.team_id, revision(team.revision)?, raw],
    )
    .map_err(sql)?;
    Ok(json!(team))
}

impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        if path.file_name().and_then(|s| s.to_str()) != Some("teams.db") {
            return Err("team_wrong_database".into());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut connection = Connection::open(path).map_err(sql)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(sql)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let application_id: i64 = tx
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .map_err(sql)?;
        let tables:i64=tx.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",[],|r|r.get(0)).map_err(sql)?;
        if application_id != APPLICATION_ID && (application_id != 0 || tables != 0) {
            return Err("team_foreign_database".into());
        }
        let version: i64 = tx
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql)?;
        if version > 6 {
            return Err("team_newer_schema".into());
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS dev_team_roles(id TEXT NOT NULL, revision INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS dev_team_templates(id TEXT NOT NULL, revision INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS dev_team_operations(id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, result TEXT NOT NULL);
            PRAGMA application_id=1280593201;").map_err(sql)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS dev_team_runs(id TEXT PRIMARY KEY,revision INTEGER NOT NULL,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_run_events(run_id TEXT NOT NULL,seq INTEGER NOT NULL,kind TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run_id,seq));
            CREATE TABLE IF NOT EXISTS dev_team_runtime_host(singleton INTEGER PRIMARY KEY CHECK(singleton=1),owner TEXT NOT NULL,epoch INTEGER NOT NULL,expires_at INTEGER NOT NULL,profile_hash TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_runtime_inbox(run_id TEXT NOT NULL,event_id TEXT NOT NULL,fingerprint TEXT NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(run_id,event_id));
            CREATE TABLE IF NOT EXISTS dev_team_evidence(run_id TEXT NOT NULL,id TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run_id,id));
            CREATE TABLE IF NOT EXISTS dev_team_projects(id TEXT PRIMARY KEY,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_file_jobs(operation_id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,project_id TEXT NOT NULL UNIQUE,source_path TEXT NOT NULL,expected_hash TEXT NOT NULL,phase TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_goals(id TEXT NOT NULL,revision INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(id,revision));
            CREATE TABLE IF NOT EXISTS dev_team_goal_execution(goal_id TEXT PRIMARY KEY,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_native_controls(run_id TEXT PRIMARY KEY,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_user_decisions(seq INTEGER PRIMARY KEY AUTOINCREMENT,run_id TEXT NOT NULL,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_deliveries(run_id TEXT NOT NULL,package_hash TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run_id,package_hash));
            CREATE TABLE IF NOT EXISTS dev_team_run_archive(run_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS dev_team_defects(id TEXT PRIMARY KEY,run_id TEXT NOT NULL,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_run_origins(run_id TEXT PRIMARY KEY,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS dev_team_pipeline_stages(run_id TEXT NOT NULL,scope TEXT NOT NULL,stage TEXT NOT NULL,body TEXT NOT NULL,PRIMARY KEY(run_id,scope,stage));
            PRAGMA user_version=4;").map_err(sql)?;
        for role in builtin_roles() {
            if latest_role(&tx, &role.role_id)?.is_none() {
                put_role(&tx, &role)?;
            }
        }
        super::autonomous::migrate(&tx)?;
        super::amendments::migrate(&tx)?;
        tx.commit().map_err(sql)?;
        Ok(Self {
            connection,
            data_root: path.parent().ok_or("team_wrong_database")?.join("files"),
        })
    }

    pub fn execute(&mut self, request: Request) -> Result<Value> {
        if matches!(&request, Request::SubmitAutonomousGoal { .. }) {
            return super::autonomous::submit(self, &request);
        }
        if let Some(id)=request.operation_id(){
            let used:bool=self.connection.query_row("SELECT EXISTS(SELECT 1 FROM dev_team_autonomous WHERE operation_id=?1)",[id],|r|r.get(0)).map_err(sql)?;
            if used{return Err("team_operation_reused".into())}
        }
        if matches!(&request, Request::CreateDefectGoal { .. }) {
            return super::defects::followup(self, &request);
        }
        if matches!(&request, Request::PrepareGoalRun { .. }) {
            return super::candidates::prepare_goal(self, &request);
        }
        if let Request::GetDelivery {
            run_id,
            package_hash,
        } = &request
        {
            return serde_json::to_value(super::delivery::get_verified(
                self,
                run_id,
                package_hash,
            )?)
            .map_err(|e| e.to_string());
        }
        if let Request::RecordAcceptance {
            run_id,
            package_hash,
            ..
        } = &request
        {
            super::delivery::get_verified(self, run_id, package_hash)?;
        }
        if matches!(&request, Request::ImportProject { .. }) {
            return super::projects::import(self, &request);
        }
        let serialized = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        let fingerprint = format!("{:x}", Sha256::digest(&serialized));
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        if let Some(operation) = request.operation_id() {
            id(operation)?;
            if tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM dev_team_file_jobs WHERE operation_id=?1)",
                    [operation],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(sql)?
            {
                return Err("team_operation_reused".into());
            }
            let old: Option<(String, String)> = tx
                .query_row(
                    "SELECT fingerprint,result FROM dev_team_operations WHERE id=?1",
                    [operation],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if let Some((old_fingerprint, result)) = old {
                if old_fingerprint != fingerprint {
                    return Err("team_operation_reused".into());
                }
                return decode(result);
            }
        }
        let value = Self::apply(&tx, &request)?;
        if let Some(operation) = request.operation_id() {
            tx.execute(
                "INSERT INTO dev_team_operations(id,fingerprint,result) VALUES(?1,?2,?3)",
                params![operation, fingerprint, value.to_string()],
            )
            .map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(value)
    }

    fn apply(tx: &Transaction<'_>, request: &Request) -> Result<Value> {
        match request {
            Request::AmendAutonomousGoal{..}=>super::amendments::submit(tx,request),
            Request::ControlAutonomousGoal{session_id,goal_id,control,..}=>super::autonomous::control(tx,session_id,goal_id,control),
            Request::SubmitAutonomousGoal { .. } => Err("team_autonomous_request".into()),
            Request::GetAutonomousGoals { session_id } => super::autonomous::list(tx, session_id),
            Request::GetRunExecution{run_id}=>super::native_service::for_run(tx,run_id),
            Request::StopGoal {goal_id,expected_goal_revision,..}=>super::native_service::stop_goal(tx,goal_id,*expected_goal_revision),
            Request::StartGoal { goal_id, expected_goal_revision, .. } => super::native_service::queue(tx,goal_id,*expected_goal_revision),
            Request::GetGoalExecution { goal_id } => super::native_service::get(tx,goal_id),
            Request::CreateDefectGoal { .. } => Err("team_defect_request".into()),
            Request::ListArchivedRuns {} => super::controller::list_archived(tx),
            Request::RestoreRun {
                run_id,
                expected_control_revision,
                ..
            } => super::collaboration::restore(tx, run_id, *expected_control_revision),
            Request::PrepareGoalRun { .. } => Err("team_goal_run_request".into()),
            Request::AnswerRunTaskFromPhone{run_id,expected_control_revision,task_id,dispatch_id,answer,..}=>super::collaboration::answer_as(tx,run_id,*expected_control_revision,task_id,dispatch_id,answer,"phone-user"),
            Request::AnswerRunTask {
                run_id,
                expected_control_revision,
                task_id,
                dispatch_id,
                answer,
                ..
            } => super::collaboration::answer(
                tx,
                run_id,
                *expected_control_revision,
                task_id,
                dispatch_id,
                answer,
            ),
            Request::ReplaceRunMember {
                run_id,
                expected_control_revision,
                previous_member_id,
                member,
                ..
            } => super::collaboration::replace(
                tx,
                run_id,
                *expected_control_revision,
                previous_member_id,
                member,
            ),
            Request::ArchiveRun {
                run_id,
                expected_control_revision,
                ..
            } => super::collaboration::archive(tx, run_id, *expected_control_revision),
            Request::ReportRunDefect {
                run_id,
                package_hash,
                summary,
                reproduction,
                expected,
                actual,
                ..
            } => super::collaboration::report_defect(
                tx,
                run_id,
                package_hash,
                summary,
                reproduction,
                expected,
                actual,
            ),
            Request::RunDefects { run_id } => super::collaboration::defects(tx, run_id),
            Request::GetDelivery { .. } => Err("team_delivery_request".into()),
            Request::SetRunMemberAdmission {
                run_id,
                expected_control_revision,
                member_id,
                accepting_tasks,
                ..
            } => super::controller::set_admission(
                tx,
                run_id,
                *expected_control_revision,
                member_id,
                *accepting_tasks,
            ),
            Request::ControlRunIntent {
                run_id,
                expected_control_revision,
                control,
                ..
            } => if let Some(value)=super::native_service::queue_control(tx,run_id,*expected_control_revision,control)?{Ok(value)}else{super::controller::control_intent(tx, run_id, *expected_control_revision, control)},
            Request::SaveGoal { goal, .. } => super::operator::save_goal(tx, goal),
            Request::GetGoal { goal_id } => {
                serde_json::to_value(super::operator::get_goal(tx, goal_id)?)
                    .map_err(|e| e.to_string())
            }
            Request::ListGoals {} => super::operator::list_goals(tx),
            Request::RecordAcceptance { .. } => super::operator::record_acceptance(tx, request),
            Request::RunDecisions { run_id } => super::operator::decisions(tx, run_id),
            Request::ImportProject { .. } => Err("team_project_request".into()),
            Request::ListProjects {} => super::projects::list(tx),
            Request::GetProject { project_id } => {
                serde_json::to_value(super::projects::get(tx, project_id)?)
                    .map_err(|e| e.to_string())
            }
            Request::PrepareRun { plan, .. } => super::controller::prepare(
                tx,
                plan,
                u64::try_from(crate::store::now_ms()).map_err(|_| "team_invalid_time")?,
            ),
            Request::GetRun { run_id } => {
                serde_json::to_value(super::controller::get(tx, run_id)?).map_err(|e| e.to_string())
            }
            Request::ListRuns {} => super::controller::list(tx),
            Request::RunEvents { run_id, after_seq } => {
                super::controller::events(tx, run_id, *after_seq)
            }
            Request::GetRunEvidence {
                run_id,
                evidence_id,
            } => super::controller::evidence(tx, run_id, evidence_id),
            Request::ControlRun {
                run_id,
                expected_revision,
                control,
                ..
            } => super::controller::control(tx, run_id, *expected_revision, control),
            Request::List {} => {
                let mut statement=tx.prepare("SELECT body FROM dev_team_roles r WHERE revision=(SELECT MAX(revision) FROM dev_team_roles WHERE id=r.id) ORDER BY id").map_err(sql)?;
                let roles = statement
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sql)?
                    .map(|r| decode::<Role>(r.map_err(sql)?).map(role_summary))
                    .collect::<Result<Vec<_>>>()?;
                let mut statement=tx.prepare("SELECT body FROM dev_team_templates t WHERE revision=(SELECT MAX(revision) FROM dev_team_templates WHERE id=t.id) ORDER BY id").map_err(sql)?;
                let teams = statement
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sql)?
                    .map(|r| decode::<Team>(r.map_err(sql)?).map(team_summary))
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!({"roles":roles,"teams":teams}))
            }
            Request::GetRole {
                role_id,
                revision: role_revision,
            } => {
                id(role_id)?;
                Ok(json!(exact_role(
                    tx,
                    &RoleRef {
                        role_id: role_id.clone(),
                        revision: *role_revision
                    }
                )?))
            }
            Request::GetTeam {
                team_id,
                revision: team_revision,
            } => {
                id(team_id)?;
                let raw = tx
                    .query_row(
                        "SELECT body FROM dev_team_templates WHERE id=?1 AND revision=?2",
                        params![team_id, revision(*team_revision)?],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(sql)?
                    .ok_or("team_missing")?;
                Ok(json!(decode::<Team>(raw)?))
            }
            Request::RoleHistory {
                role_id,
                before_revision,
            } => {
                id(role_id)?;
                let mut statement = tx
                    .prepare("SELECT body FROM dev_team_roles WHERE id=?1 AND (?2 IS NULL OR revision<?2) ORDER BY revision DESC LIMIT 51")
                    .map_err(sql)?;
                let mut roles = statement
                    .query_map(
                        params![role_id, before_revision.map(revision).transpose()?],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(sql)?
                    .map(|r| decode::<Role>(r.map_err(sql)?).map(role_summary))
                    .collect::<Result<Vec<_>>>()?;
                let more = roles.len() > 50;
                roles.truncate(50);
                let next = if more {
                    roles.last().and_then(|r| r["revision"].as_u64())
                } else {
                    None
                };
                Ok(json!({"roles":roles,"nextBeforeRevision":next}))
            }
            Request::SaveRole { role, .. } => {
                role.validate()?;
                if role.lifecycle == Lifecycle::Archived {
                    return Err("team_use_archive_action".into());
                }
                let previous = latest_role(tx, &role.role_id)?;
                if previous.as_ref().map_or(0, |r| r.revision) != role.revision {
                    return Err("team_revision_conflict".into());
                }
                if previous.is_none() {
                    if role.role_id.starts_with("builtin-") {
                        return Err("team_reserved_identity".into());
                    }
                    Self::limit(tx, "dev_team_roles")?;
                }
                let mut saved = role.clone();
                saved.builtin = previous.as_ref().is_some_and(|r| r.builtin);
                saved.revision = saved.revision.checked_add(1).ok_or("team_revision_limit")?;
                put_role(tx, &saved)
            }
            Request::ArchiveRole {
                role_id,
                expected_revision,
                ..
            } => {
                let mut role = latest_role(tx, role_id)?.ok_or("team_role_missing")?;
                if role.revision != *expected_revision {
                    return Err("team_revision_conflict".into());
                }
                role.revision = role.revision.checked_add(1).ok_or("team_revision_limit")?;
                role.lifecycle = Lifecycle::Archived;
                put_role(tx, &role)
            }
            Request::SaveTeam { team, .. } => {
                team.validate()?;
                if team.archived {
                    return Err("team_use_archive_action".into());
                }
                let previous = latest_team(tx, &team.team_id)?;
                if previous.as_ref().map_or(0, |t| t.revision) != team.revision {
                    return Err("team_revision_conflict".into());
                }
                if previous.is_none() {
                    Self::limit(tx, "dev_team_templates")?;
                }
                for member in &team.members {
                    let role = exact_role(tx, &member.role_ref)?;
                    let head =
                        latest_role(tx, &member.role_ref.role_id)?.ok_or("team_role_missing")?;
                    let existing_reference = previous.as_ref().is_some_and(|t| {
                        t.members.iter().any(|old| {
                            old.member_id == member.member_id && old.role_ref == member.role_ref
                        })
                    });
                    if (role.lifecycle != Lifecycle::Active
                        || head.lifecycle == Lifecycle::Archived)
                        && !existing_reference
                    {
                        return Err("team_role_inactive".into());
                    }
                    if member
                        .capabilities
                        .iter()
                        .any(|c| !role.capabilities.contains(c))
                        || !scope_contains(&role.owned_paths, &member.owned_paths)
                    {
                        return Err("team_member_exceeds_role".into());
                    }
                }
                let mut saved = team.clone();
                saved.revision = saved.revision.checked_add(1).ok_or("team_revision_limit")?;
                put_team(tx, &saved)
            }
            Request::ArchiveTeam {
                team_id,
                expected_revision,
                ..
            } => {
                let mut team = latest_team(tx, team_id)?.ok_or("team_missing")?;
                if team.revision != *expected_revision {
                    return Err("team_revision_conflict".into());
                }
                team.revision = team.revision.checked_add(1).ok_or("team_revision_limit")?;
                team.archived = true;
                put_team(tx, &team)
            }
        }
    }

    fn limit(tx: &Transaction<'_>, table: &str) -> Result<()> {
        // Table is a program-owned constant, never an IPC value.
        let count: i64 = tx
            .query_row(
                &format!("SELECT COUNT(DISTINCT id) FROM {table}"),
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if count >= 100 {
            return Err("team_configuration_limit".into());
        }
        Ok(())
    }
}
