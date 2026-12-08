//! Authenticated desktop control records. Model output has no route to this module.
use super::{
    controller, projects, quality,
    run_types::*,
    types::{self, Request, Team},
    Result,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
fn encode<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Goal {
    pub goal_id: String,
    pub revision: u64,
    pub title: String,
    pub requirement: String,
    pub project_id: String,
    pub team_id: String,
    pub team_revision: u64,
    pub max_attempts: u32,
    pub max_reworks: u32,
    pub max_duration_ms: u64,
}
pub(super) fn get_goal(tx: &Transaction<'_>, id: &str) -> Result<Goal> {
    types::id(id)?;
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_goals WHERE id=?1 ORDER BY revision DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_goal_missing")?;
    serde_json::from_str(&raw).map_err(|_| "team_goal_invalid".into())
}
pub(super) fn get_goal_revision(tx:&Transaction<'_>,id:&str,revision:u64)->Result<Goal>{
    let raw:String=tx.query_row("SELECT body FROM dev_team_goals WHERE id=?1 AND revision=?2",params![id,i64::try_from(revision).map_err(|_|"team_revision_limit")?],|r|r.get(0)).map_err(|_|"team_goal_missing")?;
    serde_json::from_str(&raw).map_err(|_|"team_goal_invalid".into())
}
pub(super) fn list_goals(tx: &Transaction<'_>) -> Result<Value> {
    let mut query=tx.prepare("SELECT body FROM dev_team_goals g WHERE revision=(SELECT MAX(revision) FROM dev_team_goals WHERE id=g.id) ORDER BY id").map_err(sql)?;
    let mut goals = Vec::new();
    for row in query
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        let g: Goal = serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_goal_invalid")?;
        goals.push(json!({"goalId":g.goal_id,"revision":g.revision,"title":g.title,"projectId":g.project_id,"teamId":g.team_id,"status":"draft"}));
    }
    Ok(json!({"goals":goals}))
}
pub(super) fn save_goal(tx: &Transaction<'_>, goal: &Goal) -> Result<Value> {
    if let Some(intake)=super::autonomous::for_goal(tx,&goal.goal_id)? {
        if goal.revision!=0 || goal.requirement!=intake.requirement || goal.project_id!=format!("{}-project",goal.goal_id) || goal.team_id!="autonomous-default-v1" || goal.team_revision!=1 || goal.max_attempts!=12 || goal.max_reworks!=2 || goal.max_duration_ms!=30*60*1000 {
            return Err("team_autonomous_goal_frozen".into())
        }
    }
    types::id(&goal.goal_id)?;
    types::id(&goal.project_id)?;
    types::id(&goal.team_id)?;
    types::text(&goal.title, 120, true)?;
    types::text(&goal.requirement, 20000, true)?;
    if !(1..=1000).contains(&goal.max_attempts)
        || goal.max_reworks > 10
        || !(1000..=86_400_000).contains(&goal.max_duration_ms)
    {
        return Err("team_invalid_run_plan".into());
    }
    projects::get(tx, &goal.project_id)?;
    let body: String = tx
        .query_row(
            "SELECT body FROM dev_team_templates WHERE id=?1 AND revision=?2",
            params![
                goal.team_id,
                i64::try_from(goal.team_revision).map_err(|_| "team_revision_limit")?
            ],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_missing")?;
    let team: Team = serde_json::from_str(&body).map_err(|_| "team_invalid_stored_data")?;
    if team.archived {
        return Err("team_template_archived".into());
    }
    let head: String = tx
        .query_row(
            "SELECT body FROM dev_team_templates WHERE id=?1 ORDER BY revision DESC LIMIT 1",
            [&goal.team_id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if serde_json::from_str::<Team>(&head)
        .map_err(|_| "team_invalid_stored_data")?
        .archived
    {
        return Err("team_template_archived".into());
    }
    let old = tx
        .query_row(
            "SELECT MAX(revision) FROM dev_team_goals WHERE id=?1",
            [&goal.goal_id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .map_err(sql)?
        .unwrap_or(0);
    if u64::try_from(old).map_err(|_| "team_goal_invalid")? != goal.revision {
        return Err("team_revision_conflict".into());
    }
    if old == 0 {
        let count: i64 = tx
            .query_row("SELECT COUNT(DISTINCT id) FROM dev_team_goals", [], |r| {
                r.get(0)
            })
            .map_err(sql)?;
        if count >= 100 {
            return Err("team_goal_limit".into());
        }
    }
    let mut saved = goal.clone();
    saved.revision = saved.revision.checked_add(1).ok_or("team_revision_limit")?;
    tx.execute(
        "INSERT INTO dev_team_goals(id,revision,body) VALUES(?1,?2,?3)",
        params![
            saved.goal_id,
            i64::try_from(saved.revision).map_err(|_| "team_revision_limit")?,
            encode(&saved)?
        ],
    )
    .map_err(sql)?;
    serde_json::to_value(saved).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Acceptance {
    pub requirement_id: String,
    pub candidate_hash: String,
    pub package_hash: String,
    pub plan_hash: String,
    pub accepted: bool,
    pub note: String,
    pub actor: String,
}
pub(super) fn record_acceptance(tx: &Transaction<'_>, request: &Request) -> Result<Value> {
    let Request::RecordAcceptance {
        run_id,
        expected_revision,
        requirement_id,
        candidate_hash,
        package_hash,
        accepted,
        note,
        ..
    } = request
    else {
        return Err("team_decision_invalid".into());
    };
    let mut run = controller::get(tx, run_id)?;
    if super::autonomous::for_run(tx,run_id)?.is_some(){return Err("team_automatic_acceptance_is_technical".into())}
    if run.revision != *expected_revision {
        return Err("team_revision_conflict".into());
    }
    if run.status != RunStatus::Completed || run.delivered() {
        return Err("team_acceptance_not_ready".into());
    }
    let proposal = run
        .pending_delivery
        .as_ref()
        .ok_or("team_acceptance_not_ready")?;
    super::delivery::record_matches(tx, &run, package_hash)?;
    if proposal.candidate_hash != *candidate_hash
        || proposal.package_hash != *package_hash
        || proposal.plan_hash != quality::fingerprint(&run.plan)?
        || !run
            .plan
            .quality_policy
            .manual_acceptance_ids
            .contains(requirement_id)
    {
        return Err("team_stale_acceptance".into());
    }
    types::text(note, 2000, false)?;
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM dev_team_user_decisions WHERE run_id=?1",
            [run_id],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if count >= 512 {
        return Err("team_decision_limit".into());
    }
    let record = Acceptance {
        requirement_id: requirement_id.clone(),
        candidate_hash: candidate_hash.clone(),
        package_hash: package_hash.clone(),
        plan_hash: proposal.plan_hash.clone(),
        accepted: *accepted,
        note: note.clone(),
        actor: "desktop-user".into(),
    };
    tx.execute(
        "INSERT INTO dev_team_user_decisions(run_id,body) VALUES(?1,?2)",
        params![run_id, encode(&record)?],
    )
    .map_err(sql)?;
    run.delivery_status = if responses(tx, &run, candidate_hash, package_hash)?
        .values()
        .any(|value| !*value)
    {
        "rejected"
    } else {
        "needsUserValidation"
    }
    .into();
    run.control_revision = run
        .control_revision
        .checked_add(1)
        .ok_or("team_revision_limit")?;
    controller::save(
        tx,
        &mut run,
        "user_acceptance",
        json!({"requirementId":requirement_id,"accepted":accepted,"actor":"desktop-user"}),
    )?;
    serde_json::to_value(run).map_err(|e| e.to_string())
}
pub(super) fn decisions(tx: &Transaction<'_>, run_id: &str) -> Result<Value> {
    controller::get(tx, run_id)?;
    let mut query = tx
        .prepare("SELECT seq,body FROM dev_team_user_decisions WHERE run_id=?1 ORDER BY seq")
        .map_err(sql)?;
    let mut result = Vec::new();
    for row in query
        .query_map([run_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sql)?
    {
        let (seq, body) = row.map_err(sql)?;
        let record: Acceptance =
            serde_json::from_str(&body).map_err(|_| "team_decision_invalid")?;
        result.push(json!({"seq":seq,"record":record}));
    }
    Ok(json!({"decisions":result}))
}
fn responses(
    tx: &Transaction<'_>,
    run: &TeamRun,
    candidate: &str,
    package: &str,
) -> Result<std::collections::BTreeMap<String, bool>> {
    let expected = quality::fingerprint(&run.plan)?;
    let mut latest = std::collections::BTreeMap::new();
    let mut query = tx
        .prepare("SELECT body FROM dev_team_user_decisions WHERE run_id=?1 ORDER BY seq")
        .map_err(sql)?;
    for row in query
        .query_map([&run.run_id], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        let record: Acceptance =
            serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_decision_invalid")?;
        if record.plan_hash == expected
            && record.candidate_hash == candidate
            && record.package_hash == package
            && record.actor == "desktop-user"
        {
            latest.insert(record.requirement_id, record.accepted);
        }
    }
    Ok(latest)
}
pub(super) fn accepted(
    tx: &Transaction<'_>,
    run: &TeamRun,
    candidate: &str,
    package: &str,
) -> Result<Vec<String>> {
    Ok(responses(tx, run, candidate, package)?
        .into_iter()
        .filter_map(|(id, accepted)| accepted.then_some(id))
        .collect())
}
