//! Start a repair goal from the exact delivered source, never from the original project.
use super::{
    candidates::transaction,
    controller, delivery,
    operator::Goal,
    quality,
    repository::Repository,
    types::{self, Request},
    Result,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
pub(super) fn followup(repo: &mut Repository, request: &Request) -> Result<Value> {
    let Request::CreateDefectGoal {
        operation_id,
        defect_id,
    } = request
    else {
        return Err("team_defect_request".into());
    };
    types::id(operation_id)?;
    types::id(defect_id)?;
    let fingerprint = quality::fingerprint(request)?;
    let previous: Option<(String, String)> = repo
        .connection
        .query_row(
            "SELECT fingerprint,result FROM dev_team_operations WHERE id=?1",
            [operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some((old, result)) = previous {
        if old != fingerprint {
            return Err("team_operation_reused".into());
        }
        return serde_json::from_str(&result).map_err(|_| "team_invalid_stored_data".into());
    }
    let (defect, run) = transaction(repo, |tx| {
        let reserved: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM dev_team_file_jobs WHERE operation_id=?1)",
                [operation_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if reserved {
            return Err("team_operation_reused".into());
        }
        let raw: String = tx
            .query_row(
                "SELECT body FROM dev_team_defects WHERE id=?1",
                [defect_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("team_defect_missing")?;
        let defect: Value = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
        let run = controller::get(tx, defect["runId"].as_str().ok_or("team_defect_missing")?)?;
        Ok((defect, run))
    })?;
    let package_hash = defect["packageHash"]
        .as_str()
        .ok_or("team_defect_missing")?;
    let package = delivery::get_verified(repo, &run.run_id, package_hash)?;
    let requirement=format!("{}\n\n修复交付版本缺陷 {}（保留原需求与行为）：\n摘要：{}\n复现步骤：{}\n预期：{}\n实际：{}",run.plan.original_requirement,defect_id,defect["summary"].as_str().unwrap_or(""),defect["reproduction"].as_str().unwrap_or(""),defect["expected"].as_str().unwrap_or(""),defect["actual"].as_str().unwrap_or(""));
    if requirement.len() > 20000 {
        return Err("team_defect_goal_too_large".into());
    }
    let key = quality::fingerprint(&json!({"defectId":defect_id}))?;
    let project_id = format!("repair-project-{key}");
    let goal_id = format!("repair-goal-{key}");
    let source = std::path::Path::new(&package.path).join("source");
    let imported = repo.execute(Request::ImportProject {
        operation_id: format!("repair-import-{key}"),
        project_id: project_id.clone(),
        name: format!(
            "修复交付 {}",
            &run.run_id.chars().take(60).collect::<String>()
        ),
        source_path: source.to_string_lossy().into_owned(),
    })?;
    if imported["manifest"]["treeHash"] != package.candidate_hash {
        return Err("team_stale_candidate".into());
    }
    let summary = defect["summary"]
        .as_str()
        .unwrap_or("缺陷修复")
        .chars()
        .take(30)
        .collect::<String>();
    let goal = Goal {
        goal_id: goal_id.clone(),
        revision: 0,
        title: format!("修复：{summary}"),
        requirement,
        project_id,
        team_id: run.plan.team_id.clone(),
        team_revision: run.plan.team_revision,
        max_attempts: run.plan.max_attempts,
        max_reworks: run.plan.max_reworks,
        max_duration_ms: run.plan.max_duration_ms,
    };
    let saved = repo.execute(Request::SaveGoal {
        operation_id: format!("repair-goal-save-{key}"),
        goal,
    })?;
    transaction(repo, |tx| {
        let mut updated = defect.clone();
        updated["followupGoalId"] = json!(goal_id);
        updated["status"] = json!("followupCreated");
        tx.execute(
            "UPDATE dev_team_defects SET body=?2 WHERE id=?1",
            params![defect_id, updated.to_string()],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO dev_team_operations(id,fingerprint,result) VALUES(?1,?2,?3)",
            params![operation_id, fingerprint, saved.to_string()],
        )
        .map_err(|e| e.to_string())?;
        Ok(saved)
    })
}
