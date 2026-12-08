use super::{repository::Repository, types::Request, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const PROTOCOL: u32 = 1;
const MAX_REQUEST: u64 = 512 * 1024;
const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Keep the running image's identity across an updater renaming the executable.
/// Windows current_exe() retains its launch name even after that file is moved.
struct HostExecutable {
    #[cfg(not(windows))]
    path: PathBuf,
    #[cfg(windows)]
    image: std::fs::File,
}
impl HostExecutable {
    fn capture() -> Result<Self> {
        Self::open(std::env::current_exe().map_err(|e| format!("team_host_executable: {e}"))?)
    }

    fn open(path: PathBuf) -> Result<Self> {
        #[cfg(windows)]
        {
            let image = std::fs::File::open(&path)
                .map_err(|e| format!("team_host_executable_missing: {}: {e}", path.display()))?;
            Ok(Self { image })
        }
        #[cfg(not(windows))]
        {
            Ok(Self { path })
        }
    }

    fn path(&self) -> Result<PathBuf> {
        #[cfg(windows)]
        let path = {
            use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
            use windows::Win32::{
                Foundation::HANDLE,
                Storage::FileSystem::{
                    GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED,
                    GETFINALPATHNAMEBYHANDLE_FLAGS, VOLUME_NAME_DOS,
                },
            };
            let mut buffer = vec![0u16; 32768];
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    HANDLE(self.image.as_raw_handle()),
                    &mut buffer,
                    GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
                )
            } as usize;
            if length == 0 || length >= buffer.len() {
                return Err(format!(
                    "team_host_executable: {}",
                    std::io::Error::last_os_error()
                ));
            }
            PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length]))
        };
        #[cfg(not(windows))]
        let path = self.path.clone();
        if !path.is_file() {
            return Err(format!("team_host_executable_missing: {}", path.display()));
        }
        Ok(path)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    protocol: u32,
    request_id: String,
    request: Request,
}

pub struct Runtime {
    path: PathBuf,
    executable: Result<HostExecutable>,
    enabled: AtomicBool,
    gate: Mutex<()>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    running: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    verified: AtomicBool,
    active_goal: Arc<Mutex<Option<String>>>,
    attached: AtomicBool,
}
impl Runtime {
    /// Deliberately no database, directory creation, host or timer here.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            executable: HostExecutable::capture(),
            enabled: AtomicBool::new(false),
            gate: Mutex::new(()),
            worker: Mutex::new(None),
            running: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            verified: AtomicBool::new(false),
            active_goal: Arc::new(Mutex::new(None)),
            attached: AtomicBool::new(false),
        }
    }
    pub fn status(&self) -> Value {
        let verified = self.verified.load(Ordering::Acquire);
        json!({"schemaVersion":1,"configurationEnabled":self.enabled.load(Ordering::Acquire),"executionAvailable":super::native_env::SUPPORTED,"executionEnabled":verified,"executionActive":self.running.load(Ordering::Acquire),"executionProfile":if verified{super::native_env::EXECUTION_PROFILE}else{"native-preflight-required"},"executionDisabledReason":if verified{""}else{"首次开始时检查现有 ChatGPT 登录和本机权限。当前支持自包含 Node 项目。"},"supportedClient":"chatgpt","maxConcurrency":1,"requiredQualityCapabilities":["verify","review"]})
    }
    pub fn set_enabled(&self, enabled: bool) -> Result<Value> {
        let _guard = self.gate.lock().map_err(|_| "team_host_unavailable")?;
        if !enabled && self.running.load(Ordering::Acquire) {
            return Err("team_execution_active".into());
        }
        self.enabled.store(enabled, Ordering::Release);
        Ok(self.status())
    }
    pub fn request(&self, request: Request) -> Result<Value> {
        let _guard = self.gate.lock().map_err(|_| "team_host_unavailable")?;
        if !self.enabled.load(Ordering::Acquire) && !matches!(&request,Request::SubmitAutonomousGoal{..}|Request::GetAutonomousGoals{..}|Request::ControlAutonomousGoal{..}|Request::AmendAutonomousGoal{..}) {
            return Err("team_configuration_disabled".into());
        }
        if matches!(&request, Request::StartGoal { .. }) && self.running.load(Ordering::Acquire) {
            return Err("team_execution_active".into());
        }
        let start_goal = match &request {
            Request::StartGoal { goal_id, .. } => Some(goal_id.clone()),
            _ => None,
        };
        let observe_goal = matches!(&request, Request::GetGoalExecution { .. });
        let stopping_goal = matches!(&request, Request::StopGoal { .. }) || matches!(&request,Request::ControlAutonomousGoal{goal_id,control:super::run_types::RunControl::Stop,..} if self.active_goal.lock().ok().and_then(|v|v.clone()).as_ref()==Some(goal_id));
        if let Request::StopGoal { goal_id, .. } = &request {
            if self
                .active_goal
                .lock()
                .map_err(|_| "team_host_unavailable")?
                .as_deref()
                != Some(goal_id.as_str())
            {
                return Err("team_execution_recovery_required".into());
            }
        }
        let timeout = if matches!(
            &request,
            Request::ImportProject { .. }
                | Request::SubmitAutonomousGoal { .. }
                | Request::PrepareGoalRun { .. }
                | Request::CreateDefectGoal { .. }
                | Request::GetDelivery { .. }
                | Request::RecordAcceptance { .. }
        ) {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(15)
        };
        let request_id = format!(
            "{}-{}",
            std::process::id(),
            REQUEST_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let envelope = Envelope {
            protocol: PROTOCOL,
            request_id: request_id.clone(),
            request,
        };
        let input = serde_json::to_vec(&envelope).map_err(|e| e.to_string())?;
        if input.len() as u64 > MAX_REQUEST {
            return Err("team_request_too_large".into());
        }
        let executable = self.executable.as_ref().map_err(Clone::clone)?.path()?;
        let mut command = Command::new(&executable);
        command
            .arg("--dev-team-host")
            .arg(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("team_host_start: {}: {e}", executable.display()))?;
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("team_host_input".into());
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("team_host_output".into());
        };
        // Keep pipe backpressure within the same process timeout as startup/DB.
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let reader = std::thread::spawn(move || {
            let mut data = Vec::new();
            stdout
                .take(MAX_RESPONSE + 1)
                .read_to_end(&mut data)
                .map(|_| data)
        });
        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if start.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(15))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("team_host_timeout");
                }
            }
        };
        let output = reader
            .join()
            .map_err(|_| "team_host_output")?
            .map_err(|_| "team_host_output")?;
        let status = status?;
        writer
            .join()
            .map_err(|_| "team_host_input")?
            .map_err(|_| "team_host_input")?;
        if output.len() as u64 > MAX_RESPONSE {
            return Err("team_response_too_large".into());
        }
        if !status.success() {
            return Err("team_host_failed".into());
        }
        let response: Value = serde_json::from_slice(&output).map_err(|_| "team_host_protocol")?;
        if response["protocol"] != PROTOCOL || response["requestId"] != request_id {
            return Err("team_host_protocol".into());
        }
        if let Some(error) = response.get("error").and_then(Value::as_str) {
            return Err(error.into());
        }
        let value = response
            .get("value")
            .cloned()
            .ok_or_else(|| "team_host_protocol".to_string())?;
        if observe_goal && value["runId"].is_string() {
            self.verified.store(true, Ordering::Release);
        }
        if stopping_goal {
            self.stop.store(true, Ordering::Release);
        }
        if let Some(id) = start_goal
            .or_else(|| value["nativeControlGoalId"].as_str().map(str::to_string))
            .filter(|_| !self.running.load(Ordering::Acquire))
        {
            let path = self.path.clone();
            let running = self.running.clone();
            let stop = self.stop.clone();
            stop.store(false, Ordering::Release);
            running.store(true, Ordering::Release);
            let active = self.active_goal.clone();
            *active.lock().map_err(|_| "team_host_unavailable")? = Some(id.clone());
            let handle = std::thread::spawn(move || {
                let _ = super::native_service::execute(&path, &id, stop);
                if let Ok(mut current) = active.lock() {
                    *current = None;
                }
                running.store(false, Ordering::Release);
            });
            *self.worker.lock().map_err(|_| "team_host_unavailable")? = Some(handle);
        }
        Ok(value)
    }

    /// Owns background dispatch and durable conversation projections, independently of an open panel.
    pub fn attach(&self, app:tauri::AppHandle) {
        if self.attached.swap(true,Ordering::AcqRel){return}
        super::decisions::bind(app.clone());
        use tauri::Manager;
        std::thread::spawn(move || loop {
            let runtime=app.state::<Runtime>();
            if runtime.path.exists() {
                if let Ok(mut repo)=Repository::open(&runtime.path) {
                    if let Err(e)=super::decisions::publish(&mut repo,&app.state::<crate::store::Store>()){eprintln!("[team-decision] projection: {e}");}
                    if let Err(e)=super::autonomous::publish(&mut repo,&app.state::<crate::store::Store>()) {eprintln!("[auto-delivery] projection: {e}");}
                    if !runtime.running.load(Ordering::Acquire) {
                        if let Ok(_guard)=runtime.gate.lock() {
                            if !runtime.running.load(Ordering::Acquire) {
                                if let Ok(intakes)=super::autonomous::pending(&mut repo) {
                                    for intake in intakes {
                                        // Failed preparation remains visible; never dispatch a partial input.
                                        if let Err(e)=super::autonomous::prepare(&mut repo,&intake) {
                                            let _=super::candidates::transaction(&mut repo,|tx|super::autonomous::event(tx,&format!("{}-prepare-error",intake.goal_id),&intake.session_id,"assistant",&format!("自动任务尚未完成准备：{e}")));
                                            continue
                                        }
                                        let job=super::candidates::transaction(&mut repo,|tx|super::native_service::get(tx,&intake.goal_id)).unwrap_or(Value::Null);
                                        if job["status"]=="stopping" && job["runId"].is_null() {
                                            if let Ok(mut stopped)=serde_json::from_value::<super::native_service::Job>(job.clone()) {
                                                stopped.status="cancelled".into();let _=super::native_service::update(&mut repo,&mut stopped,"cancelled","已停止，后台任务已收束");
                                            }continue
                                        }
                                        if !matches!(job["status"].as_str(),Some("queued"|"running"|"stopping")){continue}
                                        let path=runtime.path.clone();let running=runtime.running.clone();let stop=runtime.stop.clone();let active=runtime.active_goal.clone();let id=intake.goal_id;
                                        stop.store(false,Ordering::Release);running.store(true,Ordering::Release);
                                        if let Ok(mut value)=active.lock(){*value=Some(id.clone());}
                                        let handle=std::thread::spawn(move||{
                                            let _=super::native_service::execute(&path,&id,stop);
                                            if let Ok(mut value)=active.lock(){*value=None;}
                                            running.store(false,Ordering::Release);
                                        });
                                        if let Ok(mut worker)=runtime.worker.lock(){*worker=Some(handle);}
                                        break
                                    }
                                }
                            }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(750));
        });
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// One request per inherited private pipe. No listener, client session or worker.
pub fn run_host(path: PathBuf) -> Result<()> {
    if let Some(directory)=path.parent().and_then(std::path::Path::parent){crate::session_autonomy_runtime::bind_external_host(directory);}
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_REQUEST {
        return Err("team_request_too_large".into());
    }
    let envelope: Envelope = serde_json::from_slice(&bytes).map_err(|_| "team_host_protocol")?;
    if envelope.protocol != PROTOCOL || envelope.request_id.len() > 100 || !path.is_absolute() {
        return Err("team_host_protocol".into());
    }
    let result =
        Repository::open(&path).and_then(|mut repository| repository.execute(envelope.request));
    let mut response = json!({"protocol":PROTOCOL,"requestId":envelope.request_id});
    match result {
        Ok(value) => response["value"] = value,
        Err(error) => response["error"] = json!(error),
    }
    let output = serde_json::to_vec(&response).map_err(|e| e.to_string())?;
    if output.len() as u64 > MAX_RESPONSE {
        return Err("team_response_too_large".into());
    }
    std::io::stdout()
        .write_all(&output)
        .map_err(|e| e.to_string())
}

#[cfg(all(test, windows))]
mod executable_tests {
    use super::*;

    #[test]
    fn host_follows_the_running_image_after_rename_and_replacement() {
        let folder = std::env::temp_dir().join(format!(
            "linger-host-image-{}-{}",
            std::process::id(),
            REQUEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&folder).unwrap();
        let original = folder.join("linger.exe");
        let renamed = folder.join("linger.previous.exe");
        std::fs::write(&original, b"running image").unwrap();
        let executable = HostExecutable::open(original.clone()).unwrap();
        std::fs::rename(&original, &renamed).unwrap();
        std::fs::write(&original, b"new incompatible image").unwrap();
        assert_eq!(executable.path().unwrap(), renamed.canonicalize().unwrap());
        assert_eq!(
            std::fs::read(executable.path().unwrap()).unwrap(),
            b"running image"
        );
        drop(executable);
        std::fs::remove_file(original).unwrap();
        std::fs::remove_file(renamed).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }

    #[test]
    fn missing_host_image_reports_the_expected_path() {
        let missing =
            std::env::temp_dir().join(format!("linger-missing-host-{}.exe", std::process::id()));
        let error = HostExecutable::open(missing.clone()).err().unwrap();
        assert!(error.starts_with("team_host_executable_missing:"));
        assert!(error.contains(&missing.display().to_string()));
    }
}
