//! Actual goal/project lineage and sealed candidate contents. All file I/O precedes DB commits.
use super::{
    controller as c, operator, projects, quality, repository::Repository, run_types::*, types,
    workspace, Result,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Origin {
    pub goal_id: String,
    pub goal_revision: u64,
    pub project_id: String,
    pub baseline_hash: String,
    pub plan_hash: String,
    pub active_path: String,
    pub checkpoint_path: String,
    pub checkpoint_hash: String,
}
pub(super) struct Snapshot {
    pub path: PathBuf,
    pub hash: String,
}
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
pub(super) fn transaction<T>(
    repo: &mut Repository,
    f: impl FnOnce(&Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let tx = repo
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let value = f(&tx)?;
    tx.commit().map_err(sql)?;
    Ok(value)
}
pub(super) fn origin(tx: &Transaction<'_>, run_id: &str) -> Result<Origin> {
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_run_origins WHERE run_id=?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_run_origin_missing")?;
    serde_json::from_str(&raw).map_err(|_| "team_run_origin_invalid".into())
}
fn owned(root: &Path, path: &Path) -> Result<PathBuf> {
    let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    if path == root || !path.starts_with(root) {
        return Err("team_candidate_path".into());
    }
    Ok(path)
}
pub(super) fn active_path(repo: &mut Repository, run: &TeamRun) -> Result<PathBuf> {
    let o = transaction(repo, |tx| origin(tx, &run.run_id))?;
    if o.plan_hash != quality::fingerprint(&run.plan)? {
        return Err("team_stale_candidate".into());
    }
    owned(
        &repo.data_root.join("candidates"),
        Path::new(&o.active_path),
    )
}
pub(super) fn prepare_goal(repo: &mut Repository, request: &types::Request) -> Result<Value> {
    prepare_goal_seeded(repo, request, None)
}
pub(super) fn prepare_goal_seeded(
    repo: &mut Repository,
    request: &types::Request,
    seed: Option<&super::amendments::Seed>,
) -> Result<Value> {
    let types::Request::PrepareGoalRun {
        operation_id,
        goal_id,
        expected_goal_revision,
        plan,
    } = request
    else {
        return Err("team_goal_run_request".into());
    };
    types::id(operation_id)?;
    plan.validate()?;
    let fingerprint = quality::fingerprint(request)?;
    let replay: Option<(String, String)> = repo
        .connection
        .query_row(
            "SELECT fingerprint,result FROM dev_team_operations WHERE id=?1",
            [operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    if let Some((old, body)) = replay {
        if old != fingerprint {
            return Err("team_operation_reused".into());
        }
        return serde_json::from_str(&body).map_err(|_| "team_invalid_stored_data".into());
    }
    let (goal, project) = transaction(repo, |tx| {
        let goal = operator::get_goal(tx, goal_id)?;
        let project = projects::get(tx, &goal.project_id)?;
        let reserved: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM dev_team_file_jobs WHERE operation_id=?1)",
                [operation_id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if reserved {
            return Err("team_operation_reused".into());
        }
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM dev_team_runs WHERE id=?1)",
                [&plan.run_id],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if exists {
            return Err("team_run_exists".into());
        }
        Ok((goal, project))
    })?;
    if goal.revision != *expected_goal_revision {
        return Err("team_revision_conflict".into());
    }
    if plan.original_requirement != goal.requirement
        || plan.team_id != goal.team_id
        || plan.team_revision != goal.team_revision
        || plan.baseline_hash != project.manifest.tree_hash
        || plan.max_attempts != goal.max_attempts
        || plan.max_reworks != goal.max_reworks
        || plan.max_duration_ms != goal.max_duration_ms
    {
        return Err("team_goal_plan_mismatch".into());
    }
    let baseline = owned(
        &repo.data_root.join("projects"),
        Path::new(&project.baseline_path),
    )?;
    if workspace::verify_published(&baseline)?.tree_hash != project.manifest.tree_hash {
        return Err("team_stale_candidate".into());
    }
    let name = format!("run-{}", quality::fingerprint(&plan.run_id)?);
    let (initial, initial_hash) = if let Some(seed) = seed {
        let path = owned(
            &repo.data_root.join("candidate-snapshots"),
            Path::new(&seed.path),
        )?;
        if workspace::verify_published(&path)?.tree_hash != seed.tree_hash {
            return Err("team_replan_seed_invalid".into());
        }
        (path, seed.tree_hash.clone())
    } else {
        (baseline.clone(), project.manifest.tree_hash.clone())
    };
    let root = repo.data_root.join("candidates");
    let path = root.join(&name);
    if path.exists() {
        if workspace::verify_published(&path)?.tree_hash != initial_hash {
            return Err("team_stale_candidate".into());
        }
    } else {
        workspace::publish_copy(&initial, &root, &name)?;
    }
    let o = Origin {
        goal_id: goal_id.clone(),
        goal_revision: goal.revision,
        project_id: project.project_id,
        baseline_hash: project.manifest.tree_hash.clone(),
        plan_hash: quality::fingerprint(plan)?,
        active_path: path.to_string_lossy().into_owned(),
        checkpoint_path: initial.to_string_lossy().into_owned(),
        checkpoint_hash: initial_hash.clone(),
    };
    transaction(repo, |tx| {
        if operator::get_goal(tx, goal_id)?.revision != goal.revision {
            return Err("team_revision_conflict".into());
        }
        let raw = c::prepare(
            tx,
            plan,
            u64::try_from(crate::store::now_ms()).map_err(|_| "team_invalid_time")?,
        )?;
        let mut prepared: TeamRun =
            serde_json::from_value(raw).map_err(|_| "team_invalid_stored_run")?;
        if let Some(seed) = seed {
            prepared.candidate_hash = initial_hash.clone();
            prepared.reworks_used = seed.reworks_used;
            c::save(
                tx,
                &mut prepared,
                "replan_seeded",
                serde_json::to_value(seed).map_err(|e| e.to_string())?,
            )?;
        }
        let run = serde_json::to_value(prepared).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO dev_team_run_origins(run_id,body) VALUES(?1,?2)",
            params![
                plan.run_id,
                serde_json::to_string(&o).map_err(|e| e.to_string())?
            ],
        )
        .map_err(sql)?;
        tx.execute(
            "INSERT INTO dev_team_operations(id,fingerprint,result) VALUES(?1,?2,?3)",
            params![operation_id, fingerprint, run.to_string()],
        )
        .map_err(sql)?;
        Ok(run)
    })
}
pub(super) fn seal(repo: &mut Repository, run: &TeamRun, task: &RunTask) -> Result<Snapshot> {
    let a = task.attempts.last().ok_or("team_attempt_missing")?;
    if !a.native_terminal || !a.write_settled || task.status != TaskStatus::Validating {
        return Err("team_run_not_settled".into());
    }
    let o = transaction(repo, |tx| origin(tx, &run.run_id))?;
    let active = active_path(repo, run)?;
    let checkpoint = std::fs::canonicalize(&o.checkpoint_path).map_err(|e| e.to_string())?;
    let project_root =
        std::fs::canonicalize(repo.data_root.join("projects")).map_err(|e| e.to_string())?;
    let snapshots = repo.data_root.join("candidate-snapshots");
    let checkpoint_owned = checkpoint.starts_with(&project_root)
        || std::fs::canonicalize(&snapshots)
            .ok()
            .is_some_and(|r| checkpoint.starts_with(r));
    if !checkpoint_owned {
        return Err("team_candidate_path".into());
    }
    let before = workspace::verify_published(&checkpoint)?;
    if before.tree_hash != o.checkpoint_hash {
        return Err("team_stale_candidate".into());
    }
    let after = workspace::scan(&active)?;
    if Some(&after.tree_hash) != a.candidate_hash.as_ref() || after.tree_hash != run.candidate_hash
    {
        return Err("team_candidate_contents_mismatch".into());
    }
    let b = before
        .files
        .iter()
        .map(|e| (&e.path, e))
        .collect::<BTreeMap<_, _>>();
    let d = after
        .files
        .iter()
        .map(|e| (&e.path, e))
        .collect::<BTreeMap<_, _>>();
    let mut changed = std::collections::BTreeSet::new();
    for key in b.keys().chain(d.keys()) {
        if b.get(key) != d.get(key) {
            changed.insert((*key).clone());
        }
    }
    for path in before.directories.iter().chain(&after.directories) {
        if before.directories.contains(path) != after.directories.contains(path) {
            changed.insert(path.clone());
        }
    }
    let writer = task.definition.required_capabilities.iter().any(|c| {
        matches!(
            c,
            types::Capability::EditCandidate | types::Capability::Integrate
        )
    });
    if (!writer && !changed.is_empty())
        || changed
            .iter()
            .any(|p| !types::scope_contains(&task.definition.owned_paths, &[p.clone()]))
    {
        return Err("team_candidate_scope_exceeded".into());
    }
    let name = format!("sealed-{}", after.tree_hash);
    let path = snapshots.join(&name);
    if path.exists() {
        if workspace::verify_published(&path)?.tree_hash != after.tree_hash {
            return Err("team_candidate_contents_mismatch".into());
        }
    } else {
        workspace::publish_copy(&active, &snapshots, &name)?;
    }
    Ok(Snapshot {
        path,
        hash: after.tree_hash,
    })
}
pub(super) fn commit_checkpoint(
    tx: &Transaction<'_>,
    run: &TeamRun,
    snapshot: &Snapshot,
) -> Result<()> {
    if snapshot.hash != run.candidate_hash {
        return Err("team_stale_candidate".into());
    }
    let mut o = origin(tx, &run.run_id)?;
    o.checkpoint_hash = snapshot.hash.clone();
    o.checkpoint_path = snapshot.path.to_string_lossy().into_owned();
    tx.execute(
        "UPDATE dev_team_run_origins SET body=?2 WHERE run_id=?1",
        params![
            run.run_id,
            serde_json::to_string(&o).map_err(|e| e.to_string())?
        ],
    )
    .map_err(sql)?;
    Ok(())
}
