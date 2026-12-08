//! Host-owned, journaled integration. Preserve backups and refuse unknown source edits.
use super::{
    autonomous, candidates::transaction, controller, delivery::Package, projects, quality as q,
    repository::Repository, run_types::*, workspace, Result,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Journal {
    run_id: String,
    package_hash: String,
    plan_hash: String,
    candidate_hash: String,
    source_path: String,
    baseline_hash: String,
    environment_hash: String,
    status: String,
    checks: Vec<q::CheckEvidence>,
}
fn load(tx: &Transaction<'_>, run: &str, package: &str) -> Result<Option<Journal>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT body FROM dev_team_integrations WHERE run_id=?1 AND package_hash=?2",
            params![run, package],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    raw.map(|s| serde_json::from_str(&s).map_err(|_| "team_integration_record_invalid".into()))
        .transpose()
}
fn save(tx: &Transaction<'_>, j: &Journal) -> Result<()> {
    tx.execute("INSERT INTO dev_team_integrations(run_id,package_hash,body) VALUES(?1,?2,?3) ON CONFLICT(run_id,package_hash) DO UPDATE SET body=excluded.body",params![j.run_id,j.package_hash,serde_json::to_string(j).map_err(|e|e.to_string())?]).map_err(|e|e.to_string())?;
    Ok(())
}
fn guard(repo: &mut Repository, run: &TeamRun) -> Result<()> {
    guard_for(repo, run, false)
}
fn guard_for(repo: &mut Repository, run: &TeamRun, revision_rollback: bool) -> Result<()> {
    transaction(repo, |tx| {
        let current = controller::get(tx, &run.run_id)?;
        if revision_rollback {
            if !super::amendments::requested(super::amendments::ensure_run_current(
                tx,
                &run.run_id,
            ))? || current.blocked_reason.as_deref() == Some("finalization_stop_requested")
            {
                return Err("team_replan_not_requested".into());
            }
        } else {
            super::amendments::ensure_run_current(tx, &run.run_id)?;
        }
        if (current.pause_requested && !revision_rollback)
            || current.status != RunStatus::Completed
            || current.candidate_hash != run.candidate_hash
            || current.delivered()
        {
            return Err("team_integration_stopped_or_stale".into());
        }
        Ok(())
    })
}
fn map(m: &workspace::Manifest) -> BTreeMap<&str, &workspace::Entry> {
    m.files.iter().map(|e| (e.path.as_str(), e)).collect()
}
fn remove_checked(path: &Path, expected: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use std::{
            io::Read,
            os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        };
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
                FILE_FLAG_OPEN_REPARSE_POINT,
            },
        };
        let mut file = fs::OpenOptions::new()
            .read(true)
            .access_mode(0x80000000 | 0x00010000)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|e| format!("team_integration_file_busy: {e}"))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        use sha2::{Digest, Sha256};
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Err("team_integration_conflict".into());
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if workspace::digest(path)?.0 != expected {
            return Err("team_integration_conflict".into());
        }
        fs::remove_file(path).map_err(|e| e.to_string())
    }
}
fn partial(
    actual: &workspace::Manifest,
    before: &workspace::Manifest,
    after: &workspace::Manifest,
) -> bool {
    let old = map(before);
    let new = map(after);
    let current = map(actual);
    let paths = old
        .keys()
        .chain(new.keys())
        .chain(current.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    paths
        .into_iter()
        .all(|p| current.get(p) == old.get(p) || current.get(p) == new.get(p))
        && actual
            .directories
            .iter()
            .all(|d| before.directories.contains(d) || after.directories.contains(d))
}
fn write_changes(
    repo: &mut Repository,
    run: &TeamRun,
    source: &Path,
    before: &workspace::Manifest,
    after: &workspace::Manifest,
    content: &Path,
    revision_rollback: bool,
) -> Result<()> {
    let initial = workspace::scan(source)?;
    if !partial(&initial, before, after) {
        return Err("team_integration_conflict".into());
    }
    let old = map(before);
    let new = map(after);
    let current = map(&initial);
    // Directory creation and deletion are included in the journal's frozen manifests.
    for d in &after.directories {
        guard_for(repo, run, revision_rollback)?;
        fs::create_dir_all(source.join(d)).map_err(|e| e.to_string())?;
    }
    let paths = old
        .keys()
        .chain(new.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for path in paths {
        guard_for(repo, run, revision_rollback)?;
        let want = new.get(path);
        if current.get(path) == want {
            continue;
        }
        if current.get(path) != old.get(path) {
            return Err("team_integration_conflict".into());
        }
        let target = source.join(path);
        let parent = target.parent().ok_or("team_integration_path")?;
        if !fs::canonicalize(parent)
            .map_err(|e| e.to_string())?
            .starts_with(source)
        {
            return Err("team_integration_conflict".into());
        }
        if let Some(entry) = want {
            let bytes = fs::read(content.join(path)).map_err(|e| e.to_string())?;
            use sha2::{Digest, Sha256};
            if format!("{:x}", Sha256::digest(&bytes)) != entry.hash {
                return Err("team_delivery_changed".into());
            }
            // On Windows deny competing writers while checking and replacing file contents.
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true);
            if current.contains_key(path) {
                options.create(false);
            } else {
                options.create_new(true);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(0).custom_flags(
                    windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0,
                );
            }
            let mut file = options
                .open(&target)
                .map_err(|e| format!("team_integration_file_busy: {e}"))?;
            if let Some(previous) = current.get(path) {
                use std::io::Read;
                let mut existing = Vec::new();
                file.read_to_end(&mut existing).map_err(|e| e.to_string())?;
                if format!("{:x}", Sha256::digest(&existing)) != previous.hash {
                    return Err("team_integration_conflict".into());
                }
                use std::io::{Seek, SeekFrom};
                file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            }
            file.set_len(0).map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        } else {
            // Compare again immediately before deletion; a changed file is preserved.
            remove_checked(
                &target,
                &current.get(path).ok_or("team_integration_conflict")?.hash,
            )?;
        }
    }
    let mut removed = before
        .directories
        .iter()
        .filter(|d| !after.directories.contains(d))
        .collect::<Vec<_>>();
    removed.sort_by_key(|d| std::cmp::Reverse(d.len()));
    for d in removed {
        guard_for(repo, run, revision_rollback)?;
        let p = source.join(d);
        if p.exists() {
            fs::remove_dir(p).map_err(|_| "team_integration_conflict")?;
        }
    }
    if workspace::scan(source)?.tree_hash != after.tree_hash {
        return Err("team_integration_conflict".into());
    }
    Ok(())
}
pub(super) fn apply(
    repo: &mut Repository,
    run: &TeamRun,
    package: &Package,
    environment: &str,
) -> Result<PathBuf> {
    guard(repo, run)?;
    let (intake, project, prior) = transaction(repo, |tx| {
        let intake =
            autonomous::for_run(tx, &run.run_id)?.ok_or("team_autonomous_record_missing")?;
        let origin = super::candidates::origin(tx, &run.run_id)?;
        let project = projects::get(tx, &origin.project_id)?;
        Ok((
            intake,
            project,
            load(tx, &run.run_id, &package.package_hash)?,
        ))
    })?;
    if project.source_path != intake.source_path {
        return Err("team_integration_source_mismatch".into());
    }
    let source = fs::canonicalize(&intake.source_path).map_err(|e| e.to_string())?;
    let target = Path::new(&package.path).join("source");
    let after = workspace::scan(&target)?;
    if after.tree_hash != run.candidate_hash {
        return Err("team_stale_candidate".into());
    }
    if prior.is_none() {
        if workspace::scan(&source)?.tree_hash != project.manifest.tree_hash {
            return Err("team_integration_conflict".into());
        }
        let j = Journal {
            run_id: run.run_id.clone(),
            package_hash: package.package_hash.clone(),
            plan_hash: q::fingerprint(&run.plan)?,
            candidate_hash: run.candidate_hash.clone(),
            source_path: source.to_string_lossy().into_owned(),
            baseline_hash: project.manifest.tree_hash.clone(),
            environment_hash: environment.into(),
            status: "prepared".into(),
            checks: vec![],
        };
        // The immutable imported baseline is the recovery copy, retained after every outcome.
        transaction(repo, |tx| save(tx, &j))?;
    }
    write_changes(
        repo,
        run,
        &source,
        &project.manifest,
        &after,
        &target,
        false,
    )?;
    Ok(source)
}
pub(super) fn verified(
    repo: &mut Repository,
    run: &TeamRun,
    package: &Package,
    environment: &str,
    checks: Vec<q::CheckEvidence>,
) -> Result<()> {
    let mut j = transaction(repo, |tx| load(tx, &run.run_id, &package.package_hash))?
        .ok_or("team_integration_record_missing")?;
    if workspace::scan(Path::new(&j.source_path))?.tree_hash != run.candidate_hash {
        return Err("team_integration_conflict".into());
    }
    q::verify_checks(
        &run.plan.quality_policy,
        &q::binding(&run.plan)?,
        &q::VerificationScope::Integrated {
            package_hash: package.package_hash.clone(),
        },
        &run.candidate_hash,
        environment,
        &checks,
    )?;
    guard(repo, run)?;
    j.status = "verified".into();
    j.environment_hash = environment.into();
    j.checks = checks;
    transaction(repo, |tx| save(tx, &j))
}
pub(super) fn rollback(repo: &mut Repository, run: &TeamRun, package: &Package) -> Result<()> {
    let (j, project) = transaction(repo, |tx| {
        let j = load(tx, &run.run_id, &package.package_hash)?
            .ok_or("team_integration_record_missing")?;
        let origin = super::candidates::origin(tx, &run.run_id)?;
        Ok((j, projects::get(tx, &origin.project_id)?))
    })?;
    let source = Path::new(&j.source_path);
    let candidate = workspace::scan(&Path::new(&package.path).join("source"))?;
    if workspace::scan(source)?.tree_hash != run.candidate_hash {
        return Err("team_integration_conflict".into());
    }
    write_changes(
        repo,
        run,
        source,
        &candidate,
        &project.manifest,
        Path::new(&project.baseline_path),
        false,
    )?;
    let mut j = j;
    j.status = "rolledBack".into();
    j.checks.clear();
    transaction(repo, |tx| save(tx, &j))
}
pub(super) fn verify_receipt(
    tx: &Transaction<'_>,
    run: &TeamRun,
    package: &str,
    environment: &str,
) -> Result<()> {
    let j = load(tx, &run.run_id, package)?.ok_or("team_integration_verification_required")?;
    if j.status != "verified"
        || j.plan_hash != q::fingerprint(&run.plan)?
        || j.candidate_hash != run.candidate_hash
        || j.environment_hash != environment
    {
        return Err("team_integration_verification_required".into());
    }
    q::verify_checks(
        &run.plan.quality_policy,
        &q::binding(&run.plan)?,
        &q::VerificationScope::Integrated {
            package_hash: package.into(),
        },
        &run.candidate_hash,
        environment,
        &j.checks,
    )
}
pub(super) fn rollback_for_revision(repo: &mut Repository, run: &TeamRun) -> Result<()> {
    let Some(proposal) = &run.pending_delivery else {
        return Ok(());
    };
    let Some(mut journal) = transaction(repo, |tx| load(tx, &run.run_id, &proposal.package_hash))?
    else {
        return Ok(());
    };
    if journal.status == "rolledBack" {
        return Ok(());
    }
    let package = super::delivery::get_verified(repo, &run.run_id, &proposal.package_hash)?;
    let origin = transaction(repo, |tx| super::candidates::origin(tx, &run.run_id))?;
    let project = transaction(repo, |tx| projects::get(tx, &origin.project_id))?;
    let candidate = workspace::scan(&Path::new(&package.path).join("source"))?;
    write_changes(
        repo,
        run,
        Path::new(&journal.source_path),
        &candidate,
        &project.manifest,
        Path::new(&project.baseline_path),
        true,
    )?;
    journal.status = "rolledBack".into();
    journal.checks.clear();
    transaction(repo, |tx| save(tx, &journal))
}
