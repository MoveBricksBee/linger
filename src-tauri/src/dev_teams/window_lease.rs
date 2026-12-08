//! Private native teams and visible desktop operations use separate file locks.
//! Team members run through their own app-server, never the visible desktop page.
//! Native jobs are durably named before execution.
//! A stale owner is reclaimed only after every recorded kernel Job is drained.
use super::{types, Result};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
const BUSY: &str = "ChatGPT 原生执行器正在被另一个团队任务使用，请先暂停或停止并等待释放";
const DESKTOP_BUSY: &str = "ChatGPT 桌面正在提交消息或应用设置，请稍后重试";
const MAX_RECORD: u64 = 32 * 1024;
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    version: u32,
    run_id: String,
    window_id: String,
    process_identity: String,
    created_at_ms: i64,
    #[serde(default)]
    owner_pid: u32,
    #[serde(default)]
    owner_started_at: u64,
    #[serde(default)]
    instance_id: String,
    #[serde(default)]
    jobs: Vec<String>,
}
fn path(port: u16) -> Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|p| {
                PathBuf::from(p).join(if cfg!(target_os = "macos") {
                    "Library/Application Support"
                } else {
                    ".local/share"
                })
            })
        })
        .ok_or("team_window_storage_unavailable")?;
    Ok(local
        .join("LingerDesktopControl")
        .join(format!("chatgpt-{port}.lock")))
}
fn owner_path(path: &Path) -> PathBuf {
    path.with_extension("owner.json")
}
fn desktop_path(native_path: &Path) -> PathBuf {
    native_path.with_extension("desktop.lock")
}
fn lock(path: &Path, busy: &str) -> Result<File> {
    fs::create_dir_all(path.parent().ok_or("team_window_storage_unavailable")?)
        .map_err(|e| e.to_string())?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => busy.to_string(),
        std::fs::TryLockError::Error(error) => format!("ChatGPT 控制锁不可用：{error}"),
    })?;
    Ok(file)
}
fn decode(mut input: impl Read) -> Result<Option<Record>> {
    let mut body = Vec::new();
    (&mut input)
        .take(MAX_RECORD + 1)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    if body.len() as u64 > MAX_RECORD {
        return Err("team_window_record_invalid".into());
    }
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| "team_window_record_invalid".into())
}
fn read(path: &Path, file: &mut File) -> Result<Option<Record>> {
    match File::open(owner_path(path)) {
        Ok(input) => decode(input),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            decode(file)
        }
        Err(e) => Err(e.to_string()),
    }
}
fn replace(stage: &Path, target: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(source: *const u16, destination: *const u16, flags: u32) -> i32;
        }
        let from: Vec<u16> = stage.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 9) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    #[cfg(not(windows))]
    fs::rename(stage, target).map_err(|e| e.to_string())?;
    Ok(())
}
fn write(path: &Path, file: &mut File, record: Option<&Record>) -> Result<()> {
    let target = owner_path(path);
    if let Some(record) = record {
        let bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err("team_window_record_invalid".into());
        }
        let stage = target.with_file_name(format!(
            "{}.{}",
            target
                .file_name()
                .ok_or("team_window_storage_unavailable")?
                .to_string_lossy(),
            crate::store::gen_id("preparing-")
        ));
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&stage)
            .map_err(|e| e.to_string())?;
        output.write_all(&bytes).map_err(|e| e.to_string())?;
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        if let Err(error) = replace(&stage, &target) {
            let _ = fs::remove_file(&stage);
            return Err(error);
        }
    }
    // Clear legacy contents before removing a complete sidecar, never after it.
    file.set_len(0).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    if record.is_none() {
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
fn drained(record: &Record) -> Result<()> {
    if record.version != 2 || record.owner_pid == 0 || record.instance_id.is_empty() {
        return Err("team_window_legacy_reconciliation_required".into());
    }
    types::id(&record.instance_id)?;
    if record.jobs.len() > 128 {
        return Err("team_window_record_invalid".into());
    }
    for job in &record.jobs {
        if !super::native_job::matches_owner(job, record.owner_pid, record.owner_started_at) {
            return Err("team_window_record_invalid".into());
        }
        if !super::native_job::is_drained(job)? {
            return Err(BUSY.into());
        }
    }
    // The lock being available means the old scope cannot admit further jobs:
    // its registration context holds only a Weak reference to this locked File.
    Ok(())
}
struct Scope {
    file: File,
    path: PathBuf,
    record: Record,
}
thread_local! {static CURRENT:RefCell<Option<Weak<Mutex<Scope>>>>=const{RefCell::new(None)};}
pub(super) struct Registration {
    scope: Weak<Mutex<Scope>>,
    instance: String,
    name: String,
}
impl Registration {
    pub(super) fn complete(self) -> Result<()> {
        let Some(scope) = self.scope.upgrade() else {
            return Ok(());
        };
        let mut scope = scope.lock().map_err(|_| "team_window_record_invalid")?;
        if scope.record.instance_id != self.instance {
            return Err("team_window_owner_changed".into());
        }
        scope.record.jobs.retain(|job| job != &self.name);
        let record = scope.record.clone();
        let path = scope.path.clone();
        write(&path, &mut scope.file, Some(&record))
    }
}
pub(super) fn register_native_job(name: &str) -> Result<Option<Registration>> {
    CURRENT.with(|current| {
        let value = current.borrow();
        let Some(weak) = value.as_ref() else {
            return Ok(None);
        };
        let scope = weak
            .upgrade()
            .ok_or("team_window_registration_context_lost")?;
        let mut scope = scope.lock().map_err(|_| "team_window_record_invalid")?;
        if !super::native_job::matches_owner(name, scope.record.owner_pid, scope.record.owner_started_at)
            || scope.record.jobs.len() >= 128
        {
            return Err("team_window_job_invalid".into());
        }
        if !scope.record.jobs.iter().any(|j| j == name) {
            scope.record.jobs.push(name.to_string());
        }
        let record = scope.record.clone();
        let path = scope.path.clone();
        // Registration is durable BEFORE the suspended child can execute.
        write(&path, &mut scope.file, Some(&record))?;
        Ok(Some(Registration {
            scope: weak.clone(),
            instance: record.instance_id,
            name: name.to_string(),
        }))
    })
}
pub(crate) struct OrdinaryGuard {
    _file: File,
}
fn ordinary_at(path: &Path) -> Result<OrdinaryGuard> {
    let mut file = lock(path, DESKTOP_BUSY)?;
    if let Some(record) = read(path, &mut file)? {
        drained(&record)?;
        release_common_record(&record)?;
        write(path, &mut file, None)?;
    }
    CURRENT.with(|c| {
        if c.borrow().as_ref().is_some_and(|w| w.upgrade().is_none()) {
            *c.borrow_mut() = None;
        }
    });
    Ok(OrdinaryGuard { _file: file })
}
fn release_common_record(record:&Record)->Result<()>{
    match crate::session_autonomy_runtime::external_release(&format!("legacy-team:{}",record.run_id),true){
        Ok(())=>Ok(()),Err(e) if e=="autonomy_stale_owner"=>Ok(()),Err(e)=>Err(e)
    }
}
/// The exclusive native lock plus all recorded kernel Jobs being empty proves
/// a crashed predecessor can neither write nor register another process.
pub(crate) fn reconcile_common(port:u16)->Result<()>{
    let path=path(port)?;let mut file=lock(&path,BUSY)?;
    if let Some(record)=read(&path,&mut file)?{
        if crate::session_autonomy_runtime::external_claim_present(&format!("legacy-team:{}",record.run_id))?{
            drained(&record)?;release_common_record(&record)?;write(&path,&mut file,None)?;
        }
    }
    Ok(())
}
pub(crate) fn ordinary(port: u16) -> Result<OrdinaryGuard> {
    // Keep the native filename for coordination with already-running teams.
    // Their private stdio execution cannot contend with desktop page mutation.
    ordinary_at(&desktop_path(&path(port)?))
}
pub(super) struct TeamWindow {
    scope: Arc<Mutex<Scope>>,
    nonce: String,
    run_id: String,
}
impl TeamWindow {
    pub(super) fn acquire(
        port: u16,
        run_id: &str,
        window_id: &str,
        process_identity: &str,
        resume: bool,
    ) -> Result<Self> {
        Self::acquire_at(&path(port)?, run_id, window_id, process_identity, resume)
    }
    fn acquire_at(
        path: &Path,
        run_id: &str,
        window_id: &str,
        process_identity: &str,
        _resume: bool,
    ) -> Result<Self> {
        types::id(run_id)?;
        types::text(window_id, 200, true)?;
        types::text(process_identity, 400, true)?;
        let mut file = lock(path, BUSY)?;
        if let Some(record) = read(path, &mut file)? {
            drained(&record)?;
            release_common_record(&record)?;
        }
        let (owner_pid, owner_started_at) = super::native_job::owner_stamp()?;
        let nonce = crate::store::gen_id("team-window-");
        let record = Record {
            version: 2,
            run_id: run_id.into(),
            window_id: window_id.into(),
            process_identity: process_identity.into(),
            created_at_ms: crate::store::now_ms(),
            owner_pid,
            owner_started_at,
            instance_id: nonce.clone(),
            jobs: vec![],
        };
        let common=format!("legacy-team:{run_id}");
        // Record zero writers before claiming the shared database fence. A crash
        // on either side leaves the locked native record available as proof.
        write(path,&mut file,Some(&record))?;
        if let Err(error)=crate::session_autonomy_runtime::external_claim_fresh(&common){
            write(path,&mut file,None)?;return Err(error);
        }
        let scope = Arc::new(Mutex::new(Scope {
            file,
            path: path.to_path_buf(),
            record,
        }));
        CURRENT.with(|c| *c.borrow_mut() = Some(Arc::downgrade(&scope)));
        Ok(Self {
            scope,
            nonce,
            run_id: run_id.into(),
        })
    }
    pub(super) fn nonce(&self) -> &str {
        &self.nonce
    }
    pub(super) fn run_id(&self) -> &str {
        &self.run_id
    }
    pub(super) fn release(self) -> Result<()> {
        let mut scope = self
            .scope
            .lock()
            .map_err(|_| "team_window_record_invalid")?;
        drained(&scope.record)?;
        let path = scope.path.clone();
        crate::session_autonomy_runtime::external_release(&format!("legacy-team:{}",self.run_id),true)?;
        write(&path, &mut scope.file, None)?;
        CURRENT.with(|c| {
            let matching = c
                .borrow()
                .as_ref()
                .and_then(Weak::upgrade)
                .is_some_and(|p| Arc::ptr_eq(&p, &self.scope));
            if matching {
                *c.borrow_mut() = None;
            }
        });
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        std::env::temp_dir()
            .join(crate::store::gen_id("linger-window-lease-"))
            .join("owner.lock")
    }
    #[test]
    fn private_native_team_does_not_block_desktop_operations() {
        let path = fixture();
        let desktop = desktop_path(&path);
        assert_ne!(path, desktop);
        assert_ne!(owner_path(&path), owner_path(&desktop));
        let owner = TeamWindow::acquire_at(&path, "run", "page", "native:account", false).unwrap();
        let ordinary = ordinary_at(&desktop).expect("desktop remains usable while a private team runs");
        assert!(matches!(ordinary_at(&desktop), Err(error) if error == DESKTOP_BUSY),
            "desktop mutations still exclude each other, with an accurate error");
        assert!(matches!(TeamWindow::acquire_at(&path, "other", "page", "native:account", false),
            Err(error) if error == BUSY), "native teams still exclude each other");
        drop(ordinary);
        assert!(ordinary_at(&desktop).is_ok());
        owner.release().unwrap();
    }
    #[test]
    fn desktop_operation_does_not_block_a_private_native_team() {
        let path = fixture();
        let _ordinary = ordinary_at(&desktop_path(&path)).unwrap();
        TeamWindow::acquire_at(&path, "run", "page", "native:account", false)
            .expect("the private engine does not use the desktop page").release().unwrap();
    }
    #[test]
    fn invalid_native_owner_does_not_disable_desktop_operations() {
        let path = fixture();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(owner_path(&path), b"{incomplete native record").unwrap();
        assert!(TeamWindow::acquire_at(&path, "run", "page", "account", false).is_err());
        assert!(ordinary_at(&desktop_path(&path)).is_ok());
    }
    #[test]
    fn participating_controllers_exclude_each_other_and_release_after_drain() {
        let path = fixture();
        let ordinary = ordinary_at(&path).unwrap();
        assert!(TeamWindow::acquire_at(&path, "run", "page", "account", false).is_err());
        drop(ordinary);
        let owner = TeamWindow::acquire_at(&path, "run", "page", "account", false).unwrap();
        assert!(ordinary_at(&path).is_err());
        assert!(TeamWindow::acquire_at(&path, "other", "page", "account", false).is_err());
        owner.release().unwrap();
        assert!(ordinary_at(&path).is_ok());
    }
    #[test]
    fn drained_scope_recovers_after_client_or_account_changes() {
        let path = fixture();
        drop(
            TeamWindow::acquire_at(&path, "run", "page", "old-account-and-binary", false).unwrap(),
        );
        let owner =
            TeamWindow::acquire_at(&path, "new-run", "page", "new-account-and-binary", true)
                .unwrap();
        owner.release().unwrap();
        assert!(ordinary_at(&path).is_ok());
    }
    #[test]
    fn malformed_and_unverifiable_legacy_records_fail_closed() {
        let path = fixture();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{bad json").unwrap();
        assert!(ordinary_at(&path).is_err());
        fs::write(&path,serde_json::to_vec(&serde_json::json!({"version":1,"runId":"old","windowId":"page","processIdentity":"unknown","createdAtMs":1})).unwrap()).unwrap();
        assert_eq!(
            ordinary_at(&path).err().unwrap(),
            "team_window_legacy_reconciliation_required"
        );
        assert!(TeamWindow::acquire_at(&path, "run", "page", "new", true).is_err());
    }
    #[test]
    fn partial_sidecar_stage_does_not_replace_the_last_complete_record() {
        let path = fixture();
        let owner = TeamWindow::acquire_at(&path, "run", "page", "account", false).unwrap();
        let expected = fs::read(owner_path(&path)).unwrap();
        fs::write(owner_path(&path).with_extension("preparing"), b"{partial").unwrap();
        assert_eq!(fs::read(owner_path(&path)).unwrap(), expected);
        owner.release().unwrap();
        assert!(ordinary_at(&path).is_ok());
    }
    #[cfg(windows)]
    #[test]
    fn live_named_job_prevents_reclaim_and_drained_job_permits_it() {
        let path = fixture();
        let owner = TeamWindow::acquire_at(&path, "run", "page", "old-account", false).unwrap();
        let mut command = std::process::Command::new("python");
        command.args(["-c", "import time;time.sleep(10)"]);
        let mut child = super::super::native_job::OwnedChild::spawn(&mut command).unwrap();
        drop(owner);
        assert!(ordinary_at(&path).is_err());
        assert!(ordinary_at(&desktop_path(&path)).is_ok(),
            "a surviving private native Job must not disable the desktop");
        assert!(TeamWindow::acquire_at(&path, "new", "page", "new-account", true).is_err());
        child.stop().unwrap();
        let next = TeamWindow::acquire_at(&path, "new", "page", "new-account", true).unwrap();
        next.release().unwrap();
        assert!(ordinary_at(&path).is_ok());
    }
    #[cfg(windows)]
    #[test]
    fn another_process_cannot_claim_the_file_while_the_team_owns_it() {
        use std::os::windows::process::CommandExt;
        let path = fixture();
        let owner = TeamWindow::acquire_at(&path, "run", "page", "account", false).unwrap();
        let status=std::process::Command::new("python").args(["-c","import sys,msvcrt;f=open(sys.argv[1],'r+b');f.seek(0)\ntry:msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)\nexcept OSError:sys.exit(0)\nsys.exit(3)"]).arg(&path).creation_flags(0x08000000).status().unwrap();
        assert!(status.success());
        owner.release().unwrap();
    }
}
