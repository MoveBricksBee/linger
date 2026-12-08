//! Reversible native-file visibility with scoped, content-bound journals.
use super::*;
use std::sync::{Mutex, OnceLock};
static MUTATIONS: OnceLock<Mutex<()>> = OnceLock::new();
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    id: String,
    kind: String,
    name: String,
    source: String,
    path: PathBuf,
    backup: PathBuf,
    sha256: String,
    disabled: bool,
    operation: String,
    #[serde(default)]
    owner_pid: u32,
    #[serde(default)]
    engine: String,
    #[serde(default)]
    sequence: u64,
}
fn location(store: &Store, ctx: &Context) -> PathBuf {
    store
        .dir()
        .join("instruction-controls")
        .join(format!("{}.json", ctx.configuration_target_id))
}
fn read(store: &Store, ctx: &Context) -> Result<Vec<Saved>, String> {
    match fs::read(location(store, ctx)) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|_| "instruction_controls_invalid".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}
fn visible(store: &Store, ctx: &Context) -> Result<Vec<Saved>, String> {
    let own = location(store, ctx);
    let stamp = |path: &Path| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    };
    let mut rows = read(store, ctx)?
        .into_iter()
        .map(|row| (row.path.clone(), (row.sequence, stamp(&own), row)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let directory = store.dir().join("instruction-controls");
    let mut budget = 4 * 1024 * 1024u64;
    if let Ok(entries) = fs::read_dir(directory) {
        for item in entries.take(256) {
            let item = item.map_err(|e| e.to_string())?;
            let path = item.path();
            if path == own
                || path.extension().and_then(|s| s.to_str()) != Some("json")
                || !item.file_type().map_err(|e| e.to_string())?.is_file()
            {
                continue;
            }
            let size = item.metadata().map_err(|e| e.to_string())?.len();
            if size > budget || size > 1_048_576 {
                continue;
            }
            budget -= size;
            let saved: Vec<Saved> =
                serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                    .map_err(|_| "instruction_controls_invalid")?;
            let updated = stamp(&path);
            for row in saved.into_iter().filter(|row| {
                row.engine == ctx.engine
                    && (row.source == "user"
                        || (matches!(row.source.as_str(), "project" | "nested")
                            && row.path.starts_with(Path::new(&ctx.workspace))))
            }) {
                if rows.get(&row.path).is_none_or(|(sequence, prior, _)| {
                    (*sequence, *prior) <= (row.sequence, updated)
                }) {
                    rows.insert(row.path.clone(), (row.sequence, updated, row));
                }
            }
        }
    }
    Ok(rows.into_values().map(|(_, _, row)| row).collect())
}
fn write(store: &Store, ctx: &Context, rows: &[Saved]) -> Result<(), String> {
    crate::account_vault::durable_write(
        &location(store, ctx),
        &serde_json::to_vec(rows).map_err(|e| e.to_string())?,
    )
}
pub(super) fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}
pub(super) fn missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}
fn release_finished(
    repo: &mut crate::session_autonomy::Repository,
    operation: &str,
) -> Result<(), String> {
    let owner = format!("instruction:{}", digest(operation.as_bytes()));
    if let Some((token, _)) = repo.claim_token(&owner)? {
        if token != owner {
            return Err("instruction_claim_changed".into());
        }
        repo.release(&owner, &token, true)?;
    }
    Ok(())
}
fn recover_saved(
    store: &Store,
    ctx: &Context,
    rows: &[Saved],
    out: &mut Inventory,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut repo =
        crate::session_autonomy::Repository::open(&store.dir().join("session_autonomy.db"))?;
    for row in rows {
        let key = format!("instruction-operation/{}", digest(row.operation.as_bytes()));
        let Some(receipt) = repo.global(&key)? else {
            continue;
        };
        if receipt.get("result").is_some() {
            release_finished(&mut repo, &row.operation)?;
            continue;
        }
        if row.owner_pid != std::process::id()
            && !crate::session_autonomy::host_process_exited(row.owner_pid).unwrap_or(false)
        {
            for current in &mut out.resources {
                if current.resource_id == row.id {
                    current.controllable = false;
                    current.reason = "另一主机仍在处理此来源文件，等待结果核对。".into();
                }
            }
            out.gaps.insert(format!("{} 的文件操作尚未收束", row.name));
            continue;
        }
        if context(store, &ctx.session_id)?.context_id != ctx.context_id {
            return Err("instruction_context_changed".into());
        }
        let (source, target) = if row.disabled {
            (&row.path, &row.backup)
        } else {
            (&row.backup, &row.path)
        };
        let source_ok = regular(source)
            && read_text(source).is_ok_and(|body| digest(body.as_bytes()) == row.sha256);
        let target_ok = regular(target)
            && read_text(target).is_ok_and(|body| digest(body.as_bytes()) == row.sha256);
        let mut applied = missing(source) && target_ok;
        // Independent files can have identical contents. Only complete an
        // interrupted move when both names still identify the same hard link.
        if source_ok && target_ok && same_file::is_same_file(source, target).unwrap_or(false) {
            fs::remove_file(source).map_err(|e| e.to_string())?;
            applied = true;
        }
        let conflict = !applied && !(source_ok && missing(target));
        repo.set_global(&key,&json!({"signature":receipt["signature"],"state":"reconciled","result":{"ok":applied,"enabled":!row.disabled,"applied":applied,"conflict":conflict,"adoption":"unverified"}}))?;
        release_finished(&mut repo, &row.operation)?;
        if conflict {
            out.gap(&row.kind, format!(
                "{} 的原文件或备份已被外部修改，保留两者且未覆盖",
                row.name
            ));
        }
    }
    Ok(())
}
pub(super) fn allowed(row: &Resource) -> bool {
    let no_links = Path::new(&row.path)
        .ancestors()
        .all(|path| fs::symlink_metadata(path).is_ok_and(|meta| !meta.file_type().is_symlink()));
    matches!(row.source_kind.as_str(), "project" | "nested" | "user")
        && !row.integration_role
        && row.inline_text.is_none()
        && row.import_chain.is_empty()
        && !row.content_revision.starts_with("unavailable-")
        && regular(&row.physical_path)
        && no_links
}
pub(super) fn augment(store: &Store, ctx: &Context, out: &mut Inventory) -> Result<(), String> {
    let _guard = MUTATIONS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "instruction_controls_lock")?;
    let saved_rows = visible(store, ctx)?;
    for row in &mut out.resources {
        row.controllable = allowed(row);
        if row.controllable {
            row.reason = "可调整此来源文件的原生可见性；运行中的宿主是否重新加载仍需确认。".into();
        }
    }
    recover_saved(store, ctx, &saved_rows, out)?;
    out.resources.retain(|row| {
        !saved_rows.iter().any(|saved| {
            saved.kind == row.kind && missing(&saved.path) && row.physical_path == saved.path
        })
    });
    for saved in &saved_rows {
        if regular(&saved.path) && !out.resources.iter().any(|row| row.resource_id == saved.id) {
            out.add(ctx, &saved.path, &saved.kind, &saved.source, vec![]);
            if let Some(row) = out
                .resources
                .iter_mut()
                .find(|row| row.resource_id == saved.id)
            {
                row.controllable = allowed(row);
            }
        }
    }
    for saved in saved_rows {
        // A process crash between rename and journal update is observed from
        // the two actual files. Never recreate or overwrite an unknown file.
        if missing(&saved.path) && regular(&saved.backup) {
            if !read_text(&saved.backup).is_ok_and(|body| digest(body.as_bytes()) == saved.sha256) {
                out.gap(&saved.kind, format!("{} 的备份无法读取或内容已变化，未自动恢复", saved.name));
                continue;
            }
            out.resources.push(Resource {
                resource_id: saved.id,
                kind: saved.kind,
                name: saved.name,
                description: "此来源已停用，可恢复原文件。".into(),
                source_kind: saved.source,
                path: saved.path.to_string_lossy().into(),
                aliases: vec![],
                import_chain: vec![],
                content_revision: saved.sha256,
                configured_mode: "disabled".into(),
                conditions: json!({}),
                applicability: "disabled_at_source".into(),
                observed_loaded: "unknown".into(),
                controllable: true,
                reason: "来源文件已移到同目录备份；已有会话的缓存需宿主重新加载。".into(),
                integration_role: false,
                configuration_observations: vec![],
                physical_path: saved.backup,
                inline_text: None,
                inline_origin: None,
            });
        }
    }
    Ok(())
}
pub(super) fn apply(store: &Store, ctx: &Context, body: &Value) -> Result<Value, String> {
    let _guard = MUTATIONS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "instruction_controls_lock")?;
    let operation = text(body, "operationId");
    if operation.is_empty() || operation.len() > 200 || operation.chars().any(char::is_control) {
        return Err("instruction_invalid_operation".into());
    }
    let enabled = body["enabled"]
        .as_bool()
        .ok_or("instruction_enabled_required")?;
    let id = text(body, "resourceId");
    let mut repo =
        crate::session_autonomy::Repository::open(&store.dir().join("session_autonomy.db"))?;
    let op_key = format!("instruction-operation/{}", digest(operation.as_bytes()));
    let signature = digest(
        json!([
            ctx.configuration_target_id,
            id,
            enabled,
            text(body, "contentRevision")
        ])
        .to_string()
        .as_bytes(),
    );
    if let Some(receipt) = repo.global(&op_key)? {
        if receipt["signature"] != signature {
            return Err("instruction_operation_conflict".into());
        }
        if let Some(result) = receipt.get("result") {
            release_finished(&mut repo, operation)?;
            return Ok(result.clone());
        }
    }
    let mut saved = visible(store, ctx)?;
    let previous = saved.iter().find(|r| r.id == id).cloned();
    if previous.as_ref().is_some_and(|r| r.operation == operation) {
        let row = previous.as_ref().unwrap();
        if row.disabled == enabled {
            return Err("instruction_operation_conflict".into());
        }
        let (source, target) = if enabled { (&row.backup, &row.path) } else { (&row.path, &row.backup) };
        if missing(source) && regular(target)
            && read_text(target).is_ok_and(|body| digest(body.as_bytes()) == row.sha256) {
            let result = json!({"ok":true,"enabled":enabled,"scope":row.source,"adoption":"unverified","reloadRequired":true});
            repo.set_global(&op_key, &json!({"signature":signature,"result":result}))?;
            release_finished(&mut repo, operation)?;
            return Ok(result);
        }
    }
    let inventory = scans::snapshot(store, ctx, text(body, "inventoryRevision"))?;
    let row = inventory
        .iter()
        .find(|r| r.resource_id == id)
        .ok_or("instruction_snapshot_expired")?;
    if row.content_revision != text(body, "contentRevision") {
        return Err("instruction_content_changed".into());
    }
    if !row.controllable {
        return Err("instruction_source_read_only".into());
    }
    let previous = previous.or_else(|| {
        saved
            .iter()
            .find(|saved| saved.path == row.physical_path)
            .cloned()
    });
    let mut entry = if let Some(old) = previous {
        old
    } else {
        if enabled || !allowed(row) {
            return Err("instruction_source_read_only".into());
        }
        let file = row
            .physical_path
            .file_name()
            .ok_or("instruction_invalid_path")?
            .to_string_lossy();
        let backup = row.physical_path.with_file_name(format!(
            "{file}.linger-disabled-{}.bak",
            &row.resource_id[..16]
        ));
        Saved {
            id: id.into(),
            kind: row.kind.clone(),
            name: row.name.clone(),
            source: row.source_kind.clone(),
            path: row.physical_path.clone(),
            backup,
            sha256: row.content_revision.clone(),
            disabled: false,
            operation: String::new(),
            owner_pid: std::process::id(),
            engine: ctx.engine.clone(),
            sequence: 0,
        }
    };
    if entry.source == "project" || entry.source == "nested" {
        if !entry.path.starts_with(Path::new(&ctx.workspace)) {
            return Err("instruction_scope_mismatch".into());
        }
    }
    if !enabled && regular(&entry.path) && missing(&entry.backup) {
        entry.sha256 = row.content_revision.clone();
    }
    let (source, target) = if enabled {
        (entry.backup.clone(), entry.path.clone())
    } else {
        (entry.path.clone(), entry.backup.clone())
    };
    if !regular(&source)
        || digest(read_text(&source)?.as_bytes()) != entry.sha256
        || !missing(&target)
    {
        return Err("instruction_source_or_backup_changed".into());
    }
    let parent = source.parent().ok_or("instruction_invalid_path")?;
    if parent.canonicalize().map_err(|e| e.to_string())? != parent {
        return Err("instruction_parent_changed".into());
    }
    let owner = format!("instruction:{}", digest(operation.as_bytes()));
    let token = owner.clone();
    repo.acquire(
        &owner,
        &token,
        1,
        &[crate::session_autonomy::Resource::directory(parent)?],
    )?;
    let result = (|| {
        if context(store, &ctx.session_id)?.context_id != ctx.context_id {
            return Err("instruction_context_changed".into());
        }
        // Persist the exact original and backup identities before touching the
        // source. Retrying after an interrupted rename observes actual files.
        entry.operation = operation.into();
        entry.disabled = !enabled;
        entry.owner_pid = std::process::id();
        entry.id = id.into();
        entry.sequence = entry
            .sequence
            .checked_add(1)
            .ok_or("instruction_revision_exhausted")?;
        if let Some(old) = saved.iter_mut().find(|r| r.path == entry.path) {
            *old = entry.clone();
        } else {
            saved.push(entry.clone());
        }
        write(store, ctx, &saved)?;
        repo.set_global(&op_key, &json!({"signature":signature,"state":"prepared"}))?;
        // hard_link is create-new on both Windows and Unix. Unlike rename,
        // it cannot replace a file created by an editor after our preflight.
        fs::hard_link(&source, &target).map_err(|e| format!("instruction_move_failed: {e}"))?;
        if !same_file::is_same_file(&source, &target).unwrap_or(false)
            || digest(read_text(&source)?.as_bytes()) != entry.sha256
            || digest(read_text(&target)?.as_bytes()) != entry.sha256
        {
            return Err("instruction_source_changed_during_move".into());
        }
        fs::remove_file(&source)
            .map_err(|e| format!("instruction_source_cleanup_required: {e}"))?;
        write(store, ctx, &saved)?;
        let result = json!({"ok":true,"enabled":enabled,"scope":entry.source,"adoption":"unverified","reloadRequired":true});
        repo.set_global(&op_key, &json!({"signature":signature,"result":result}))?;
        Ok(result)
    })();
    repo.release(&owner, &token, true)?;
    result
}
