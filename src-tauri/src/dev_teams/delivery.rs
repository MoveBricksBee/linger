//! Host-owned source delivery packages. No command execution, installation or deployment.
use super::{
    controller, quality,
    repository::Repository,
    run_types::{RunStatus, TaskStatus, TeamRun},
    types, workspace, Result,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Package {
    pub run_id: String,
    pub candidate_hash: String,
    pub plan_hash: String,
    pub package_hash: String,
    pub path: String,
    pub instructions: String,
}
#[derive(Clone)]
pub(super) struct PackageWitness {
    run_id: String,
    candidate_hash: String,
    plan_hash: String,
    package_hash: String,
}
impl PackageWitness {
    pub(super) fn matches(&self, run: &TeamRun, package_hash: &str) -> bool {
        self.run_id == run.run_id
            && self.candidate_hash == run.candidate_hash
            && self.package_hash == package_hash
            && quality::fingerprint(&run.plan).ok().as_deref() == Some(&self.plan_hash)
    }
}
pub(super) fn verified_host(
    repo: &mut Repository,
    host: &controller::HostToken,
    run_id: &str,
    package_hash: &str,
) -> Result<controller::HostToken> {
    let package = get_verified(repo, run_id, package_hash)?;
    Ok(controller::attach_package(
        host,
        PackageWitness {
            run_id: package.run_id,
            candidate_hash: package.candidate_hash,
            plan_hash: package.plan_hash,
            package_hash: package.package_hash,
        },
    ))
}
fn sql(e: rusqlite::Error) -> String {
    format!("team_storage: {e}")
}
pub(super) fn record_matches(
    tx: &Transaction<'_>,
    run: &TeamRun,
    package_hash: &str,
) -> Result<Package> {
    let raw: String = tx
        .query_row(
            "SELECT body FROM dev_team_deliveries WHERE run_id=?1 AND package_hash=?2",
            params![run.run_id, package_hash],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("team_delivery_missing")?;
    let p: Package = serde_json::from_str(&raw).map_err(|_| "team_delivery_invalid")?;
    if p.run_id != run.run_id
        || p.candidate_hash != run.candidate_hash
        || p.package_hash != package_hash
        || p.plan_hash != quality::fingerprint(&run.plan)?
    {
        return Err("team_stale_delivery".into());
    }
    Ok(p)
}
pub(super) fn get_verified(
    repo: &mut Repository,
    run_id: &str,
    package_hash: &str,
) -> Result<Package> {
    types::id(run_id)?;
    super::run_types::hash(package_hash)?;
    let package = {
        let tx = repo
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let run = controller::get(&tx, run_id)?;
        let p = record_matches(&tx, &run, package_hash)?;
        tx.commit().map_err(sql)?;
        p
    };
    let root =
        std::fs::canonicalize(repo.data_root.join("deliveries")).map_err(|e| e.to_string())?;
    let path = std::fs::canonicalize(&package.path).map_err(|e| e.to_string())?;
    if path == root || !path.starts_with(&root) {
        return Err("team_delivery_path".into());
    }
    if workspace::verify_published(&path)?.tree_hash != package.package_hash {
        return Err("team_delivery_changed".into());
    }
    Ok(package)
}
fn bytes_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// Called only by the trusted pipeline after writer settlement, never by a model request.
pub(super) fn publish(
    repo: &mut Repository,
    run_id: &str,
    candidate: &Path,
    instructions: &str,
) -> Result<Package> {
    types::text(instructions, 4000, true)?;
    let run = {
        let tx = repo
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let run = controller::get(&tx, run_id)?;
        tx.commit().map_err(sql)?;
        run
    };
    if run.status != RunStatus::Completed
        || run.tasks.iter().any(|t| t.status != TaskStatus::Passed)
        || run
            .tasks
            .iter()
            .flat_map(|t| &t.attempts)
            .any(|a| !a.native_terminal || !a.write_settled)
    {
        return Err("team_run_not_settled".into());
    }
    let owned =
        std::fs::canonicalize(repo.data_root.join("candidates")).map_err(|e| e.to_string())?;
    let candidate = std::fs::canonicalize(candidate).map_err(|e| e.to_string())?;
    if candidate == owned || !candidate.starts_with(&owned) {
        return Err("team_delivery_path".into());
    }
    let source = workspace::scan(&candidate)?;
    if source.tree_hash != run.candidate_hash {
        return Err("team_stale_candidate".into());
    }
    let plan_hash = quality::fingerprint(&run.plan)?;
    let metadata=serde_json::to_vec(&serde_json::json!({"version":1,"runId":run_id,"candidateHash":run.candidate_hash,"planHash":plan_hash})).map_err(|e|e.to_string())?;
    let readme=format!("Linger source delivery\n\n{instructions}\n\nThis package requires its own clean-start verification and applicable user acceptance.\n").into_bytes();
    let mut expected_files = source
        .files
        .iter()
        .map(|e| workspace::Entry {
            path: format!("source/{}", e.path),
            bytes: e.bytes,
            hash: e.hash.clone(),
        })
        .collect::<Vec<_>>();
    expected_files.push(workspace::Entry {
        path: "DELIVERY.json".into(),
        bytes: metadata.len() as u64,
        hash: bytes_hash(&metadata),
    });
    expected_files.push(workspace::Entry {
        path: "README-LINGER.txt".into(),
        bytes: readme.len() as u64,
        hash: bytes_hash(&readme),
    });
    expected_files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut directories = vec!["source".to_string()];
    directories.extend(source.directories.iter().map(|d| format!("source/{d}")));
    directories.sort();
    let expected_hash = quality::fingerprint(
        &serde_json::json!({"files":expected_files,"directories":directories}),
    )?;
    let root = repo.data_root.join("deliveries");
    let name = format!("package-{expected_hash}");
    let destination = root.join(&name);
    if !destination.exists() {
        let stage = repo
            .data_root
            .join("delivery-staging")
            .join(crate::store::gen_id("stage-"));
        workspace::publish_copy(&candidate, &stage, "source")?;
        use std::io::Write;
        for (name, bytes) in [
            ("DELIVERY.json", metadata.as_slice()),
            ("README-LINGER.txt", readme.as_slice()),
        ] {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(stage.join(name))
                .map_err(|e| e.to_string())?;
            file.write_all(bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }
        if workspace::scan(&stage)?.tree_hash != expected_hash {
            return Err("team_delivery_changed".into());
        }
        workspace::publish_copy(&stage, &root, &name)?;
    }
    if workspace::verify_published(&destination)?.tree_hash != expected_hash {
        return Err("team_delivery_changed".into());
    }
    let p = Package {
        run_id: run_id.into(),
        candidate_hash: run.candidate_hash.clone(),
        plan_hash,
        package_hash: expected_hash,
        path: destination.to_string_lossy().into_owned(),
        instructions: instructions.into(),
    };
    let tx = repo
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let latest = controller::get(&tx, run_id)?;
    if latest.candidate_hash != run.candidate_hash
        || quality::fingerprint(&latest.plan)? != p.plan_hash
        || latest.status != RunStatus::Completed
    {
        return Err("team_stale_delivery".into());
    }
    let body = serde_json::to_string(&p).map_err(|e| e.to_string())?;
    tx.execute("INSERT INTO dev_team_deliveries(run_id,package_hash,body) VALUES(?1,?2,?3) ON CONFLICT(run_id,package_hash) DO NOTHING",params![run_id,p.package_hash,body]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(p)
}
