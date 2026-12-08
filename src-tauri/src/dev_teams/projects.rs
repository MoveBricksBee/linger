//! User-authorized input imports, with file work outside the database transaction.
use super::{
    quality,
    repository::Repository,
    types::{self, Request},
    workspace, Result,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Project {
    pub project_id: String,
    pub name: String,
    pub source_path: String,
    pub baseline_path: String,
    pub manifest: workspace::Manifest,
    pub created_at_ms: i64,
}
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
fn tx<T>(repo: &mut Repository, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
    let tx = repo
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let value = f(&tx)?;
    tx.commit().map_err(sql)?;
    Ok(value)
}
pub(super) fn get(tx: &Transaction<'_>, id: &str) -> Result<Project> {
    types::id(id)?;
    let body: String = tx
        .query_row(
            "SELECT body FROM dev_team_projects WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_project_missing")?;
    serde_json::from_str(&body).map_err(|_| "team_invalid_project".into())
}
pub(super) fn list(tx: &Transaction<'_>) -> Result<Value> {
    let mut query = tx
        .prepare("SELECT body FROM dev_team_projects ORDER BY id")
        .map_err(sql)?;
    let mut rows = Vec::new();
    for row in query
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        let p: Project =
            serde_json::from_str(&row.map_err(sql)?).map_err(|_| "team_invalid_project")?;
        rows.push(json!({"projectId":p.project_id,"name":p.name,"baselineHash":p.manifest.tree_hash,"fileCount":p.manifest.files.len(),"excluded":p.manifest.excluded}));
    }
    Ok(json!({"projects":rows}))
}
fn replay(repo: &Repository, op: &str, fingerprint: &str) -> Result<Option<Value>> {
    let prior = repo
        .connection
        .query_row(
            "SELECT fingerprint,result FROM dev_team_operations WHERE id=?1",
            [op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql)?;
    if let Some((old, body)) = prior {
        if old != fingerprint {
            return Err("team_operation_reused".into());
        }
        return Ok(Some(
            serde_json::from_str(&body).map_err(|_| "team_invalid_stored_data")?,
        ));
    }
    Ok(None)
}
pub(super) fn import(repo: &mut Repository, request: &Request) -> Result<Value> {
    let Request::ImportProject {
        operation_id,
        project_id,
        name,
        source_path,
    } = request
    else {
        return Err("team_project_request".into());
    };
    types::id(operation_id)?;
    types::id(project_id)?;
    types::text(name, 120, true)?;
    types::text(source_path, 2000, true)?;
    let source = Path::new(source_path);
    if !source.is_absolute() {
        return Err("team_project_absolute_path_required".into());
    }
    let fingerprint = quality::fingerprint(request)?;
    if let Some(result) = replay(repo, operation_id, &fingerprint)? {
        return Ok(result);
    }
    let root = repo.data_root.join("projects");
    let destination = root.join(project_id);
    let old=repo.connection.query_row("SELECT fingerprint,expected_hash,source_path FROM dev_team_file_jobs WHERE operation_id=?1",[operation_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional().map_err(sql)?;
    let expected = if let Some((old, hash, _)) = old {
        if old != fingerprint {
            return Err("team_operation_reused".into());
        }
        hash
    } else {
        let manifest = workspace::scan(source)?;
        let expected = manifest.tree_hash;
        tx(repo, |tx| {
            let count: i64 = tx
                .query_row("SELECT COUNT(*) FROM dev_team_file_jobs", [], |r| r.get(0))
                .map_err(sql)?;
            if count >= 100 {
                return Err("team_project_limit".into());
            }
            if tx
                .query_row(
                    "SELECT 1 FROM dev_team_operations WHERE id=?1",
                    [operation_id],
                    |r| r.get::<_, i32>(0),
                )
                .optional()
                .map_err(sql)?
                .is_some()
            {
                return Err("team_operation_reused".into());
            }
            let existing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM dev_team_file_jobs WHERE operation_id=?1 OR project_id=?2)",params![operation_id,project_id],|r|r.get(0)).map_err(sql)?;
            if existing {
                return Err("team_project_import_in_progress".into());
            }
            tx.execute("INSERT INTO dev_team_file_jobs(operation_id,fingerprint,project_id,source_path,expected_hash,phase) VALUES(?1,?2,?3,?4,?5,'preparing')",params![operation_id,fingerprint,project_id,source_path,expected]).map_err(sql)?;
            Ok(())
        })?;
        expected
    };
    let manifest = if destination.exists() {
        workspace::verify_published(&destination)?
    } else {
        if root.join(format!(".preparing-{project_id}")).exists() {
            return Err("team_project_import_incomplete".into());
        }
        workspace::publish_copy(source, &root, project_id)?.1
    };
    if manifest.tree_hash != expected {
        return Err("team_workspace_changed".into());
    }
    let project = Project {
        project_id: project_id.clone(),
        name: name.clone(),
        source_path: source_path.clone(),
        baseline_path: destination.to_string_lossy().into_owned(),
        manifest,
        created_at_ms: crate::store::now_ms(),
    };
    let result = serde_json::to_value(&project).map_err(|e| e.to_string())?;
    tx(repo, |tx| {
        let result_body = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        if let Some((old, body)) = tx
            .query_row(
                "SELECT fingerprint,result FROM dev_team_operations WHERE id=?1",
                [operation_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql)?
        {
            if old != fingerprint {
                return Err("team_operation_reused".into());
            }
            return serde_json::from_str(&body).map_err(|_| "team_invalid_stored_data".into());
        }
        tx.execute(
            "INSERT INTO dev_team_projects(id,body) VALUES(?1,?2)",
            params![project_id, result_body],
        )
        .map_err(sql)?;
        tx.execute(
            "UPDATE dev_team_file_jobs SET phase='ready' WHERE operation_id=?1",
            [operation_id],
        )
        .map_err(sql)?;
        tx.execute(
            "INSERT INTO dev_team_operations(id,fingerprint,result) VALUES(?1,?2,?3)",
            params![operation_id, fingerprint, result_body],
        )
        .map_err(sql)?;
        Ok(result.clone())
    })
}
