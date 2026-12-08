//! An independent per-session owner keeps SDK stdio open across GUI replacement.
//! Its process-tree proof is a Windows Job or a macOS launchd coalition.
use super::{immutable_script, process};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
#[cfg(target_os = "macos")]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
#[cfg(windows)]
use std::{ffi::OsStr, os::windows::process::CommandExt, process::Stdio};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
const GUARDIAN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/native-owner-host.exe"));
const BROKER: &[u8] = include_bytes!("native_owner.cjs");
#[cfg(windows)]
const LAUNCHER: &[u8] = include_bytes!("start_native_owner.ps1");
pub(super) const BUSY: &str = "静默会话仍有活动连接或正在完成线程绑定";
const IDLE_GRACE_MS: u64 = 300_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    version: u32,
    session: String,
    generation: String,
    cwd: PathBuf,
    #[serde(default)]
    client_account_binding: Option<Value>,
    port: u16,
    secret: String,
    job_name: String,
}

pub(super) struct Connection {
    pub process: process::OwnedProcess,
    pub sequence: u64,
    pub initialized: bool,
    pub binding: Option<Value>,
}

fn owner_dir(runtime: &Path, session: &str) -> PathBuf {
    runtime
        .join("owners")
        .join(format!("{:x}", Sha256::digest(session.as_bytes())))
}

fn current(dir: &Path, session: &str) -> Result<Option<Descriptor>, String> {
    let bytes = match fs::read(dir.join("owner.json")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let owner: Descriptor = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if owner.version != 1 || owner.session != session {
        return Err("静默会话所有者记录不匹配".into());
    }
    Ok((!process::named_job_drained(&owner.job_name)?).then_some(owner))
}

pub(super) fn live(runtime: &Path, session: &str) -> Result<bool, String> {
    current(&owner_dir(runtime, session), session).map(|owner| owner.is_some())
}

fn script(runtime: &Path, name: &str, extension: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = runtime.join(format!("{name}-{:x}.{extension}", Sha256::digest(bytes)));
    immutable_script(&path, bytes)?;
    Ok(path)
}

#[cfg(windows)]
fn launch(runtime: &Path, boot: &Path, node: &Path, mut config: Value) -> Result<(), String> {
    let job = format!(
        "Local\\LingerSession-{}-{}",
        std::process::id(),
        config["generation"].as_str().unwrap()
    );
    config["jobName"] = json!(job);
    fs::write(
        boot,
        serde_json::to_vec(&config).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let host = script(runtime, "native-owner", "exe", GUARDIAN)?;
    let broker = script(runtime, "native-owner", "cjs", BROKER)?;
    let dir = boot.parent().unwrap();
    let relative_broker = Path::new("../..").join(broker.file_name().unwrap());
    let args = [
        boot.file_name().unwrap(),
        dunce::simplified(node).as_os_str(),
        relative_broker.as_os_str(),
        OsStr::new(&job),
    ];
    // Breakaway can escape only part of a nested Job hierarchy. Schedule
    // outside the hierarchy whenever this desktop belongs to any Windows Job.
    use windows::Win32::System::{JobObjects::IsProcessInJob, Threading::GetCurrentProcess};
    let mut in_job = windows::core::BOOL::default();
    unsafe { IsProcessInJob(GetCurrentProcess(), None, &mut in_job) }.map_err(|e| e.to_string())?;
    if !in_job.as_bool() {
        let direct = Command::new(&host)
            .args(args)
            .current_dir(dir)
            .creation_flags(0x01000000 | 0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match direct {
            Ok(_) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(5) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    let launcher = script(runtime, "start-native-owner", "ps1", LAUNCHER)?;
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let result = crate::commands::no_window_command(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(dunce::simplified(&launcher))
        .arg(dunce::simplified(&host))
        .arg(dunce::simplified(dir))
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if result.status.success() {
        Ok(())
    } else {
        Err(format!(
            "独立启动静默会话失败：{}",
            String::from_utf8_lossy(&result.stderr)
        ))
    }
}

#[cfg(target_os = "macos")]
fn launch(runtime: &Path, boot: &Path, node: &Path, mut config: Value) -> Result<(), String> {
    let broker = script(runtime, "native-owner", "cjs", BROKER)?;
    let mut command = Command::new(node);
    command.arg(broker).env_remove("NODE_OPTIONS");
    crate::session_autonomy::macos_writer::launch_background(
        &command,
        boot.to_path_buf(),
        |scope| {
            config["jobName"] = json!(scope);
            let bytes = serde_json::to_vec(&config).map_err(|e| e.to_string())?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(boot)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|e| e.to_string())
        },
    )
}

fn handshake(owner: &Descriptor) -> Result<Connection, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, owner.port));
    let timeout = Some(Duration::from_secs(3));
    let mut socket =
        TcpStream::connect_timeout(&addr, timeout.unwrap()).map_err(|e| e.to_string())?;
    socket
        .set_nodelay(true)
        .and_then(|_| socket.set_read_timeout(timeout))
        .and_then(|_| socket.set_write_timeout(timeout))
        .map_err(|e| e.to_string())?;
    // Pass this same reader to Rpc, including any frames prefetched directly
    // after the handshake. A new buffered reader here would lose those frames.
    let mut reader = BufReader::new(socket.try_clone().map_err(|e| e.to_string())?);
    fn receive(stream: &mut BufReader<TcpStream>) -> Result<Value, String> {
        let mut bytes = Vec::new();
        stream
            .take(128 * 1024)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.last() != Some(&b'\n') {
            return Err("静默引擎接管握手已断开".into());
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }
    let sign = |role: &str, nonce: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(owner.secret.as_bytes())
            .expect("HMAC accepts any secret length");
        mac.update(role.as_bytes());
        mac.update(b":");
        mac.update(nonce.as_bytes());
        format!("{:x}", mac.finalize().into_bytes())
    };
    let nonce = crate::mobile::generate_token()?;
    writeln!(socket, "{}", json!({"hello":nonce})).map_err(|e| e.to_string())?;
    let challenge = receive(&mut reader)?;
    let other = challenge["nonce"]
        .as_str()
        .filter(|s| s.len() == 64)
        .ok_or("静默引擎身份校验失败")?;
    if challenge["proof"] != sign("host", &nonce) {
        return Err("静默引擎身份校验失败".into());
    }
    writeln!(socket, "{}", json!({"auth":sign("client",other)})).map_err(|e| e.to_string())?;
    let hello = receive(&mut reader)?;
    if hello["busy"] == true {
        return Err(BUSY.into());
    }
    if hello["session"] != owner.session || hello["generation"] != owner.generation {
        return Err("静默引擎绑定已变化".into());
    }
    // Winsock duplicates retain their own SO_RCVTIMEO. Clear the timeout on
    // the actual reader or an idle live SDK is killed three seconds later.
    reader
        .get_ref()
        .set_read_timeout(None)
        .and_then(|_| socket.set_read_timeout(None))
        .and_then(|_| socket.set_write_timeout(None))
        .map_err(|e| e.to_string())?;
    let sequence = hello["sequence"].as_u64().ok_or("静默引擎缺少请求序号")?;
    Ok(Connection {
        process: process::OwnedProcess::from_owner(&owner.job_name, socket, reader)?,
        initialized: hello["initialized"] == true,
        binding: hello.get("binding").filter(|b| b.is_object()).cloned(),
        sequence,
    })
}

pub(super) fn stop_detached(runtime: &Path, session: &str) -> Result<(), String> {
    if let Some(owner) = current(&owner_dir(runtime, session), session)? {
        if !handshake(&owner)?.process.stop_and_confirm() {
            return Err("静默引擎停止尚未确认".into());
        }
    }
    Ok(())
}

pub(super) fn connect(
    runtime: &Path,
    session: &str,
    cwd: &Path,
    node: &Path,
    command: &Command,
    account_binding: Option<&Value>,
) -> Result<Connection, String> {
    let dir = owner_dir(runtime, session);
    #[cfg(windows)]
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let adopt = |owner: &Descriptor| {
        if owner.client_account_binding.as_ref() != account_binding {
            return Err("后台静默引擎的账号绑定与此会话不符".into());
        }
        if owner.cwd != cwd {
            return Err("静默引擎的工作目录已经变化".into());
        }
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            match handshake(owner) {
                Err(error) if error == BUSY && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(100))
                }
                result => return result,
            }
        }
    };
    if let Some(owner) = current(&dir, session)? {
        return adopt(&owner);
    }
    let generation = crate::mobile::generate_token()?;
    let boot = dir.join(format!("{generation}.json"));
    let error_file = dir.join(format!("{generation}.json.error"));
    let mut env = serde_json::Map::new();
    // Task Scheduler starts with the login environment. Preserve explicit SDK
    // settings and profile/search paths from the actual Linger client.
    for key in [
        "CODEX_HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PATH",
        "HOME",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.into(), json!(value.to_string_lossy()));
        }
    }
    let mut remove = Vec::new();
    for (key, value) in command.get_envs() {
        let key = key.to_string_lossy().to_string();
        match value {
            Some(value) => {
                env.insert(key, json!(value.to_string_lossy()));
            }
            None => remove.push(key.to_ascii_uppercase()),
        }
    }
    let config = json!({"session":session,"generation":generation,"secret":crate::mobile::generate_token()?,
        "dir":dir,"errorFile":error_file,"graceMs":IDLE_GRACE_MS,"cwd":cwd,"clientAccountBinding":account_binding,"engine":command.get_program().to_string_lossy(),
        "args":command.get_args().map(|a|a.to_string_lossy()).collect::<Vec<_>>(),"env":env,"remove":remove});
    let result = (|| {
        launch(runtime, &boot, node, config)?;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(owner) = current(&dir, session)? {
                return adopt(&owner);
            }
            if let Ok(error) = fs::read_to_string(&error_file) {
                return Err(format!("静默引擎未启动：{error}"));
            }
            if Instant::now() >= until {
                return Err("等待独立静默引擎启动超时".into());
            }
            thread::sleep(Duration::from_millis(30));
        }
    })();
    let _ = fs::remove_file(&boot);
    let _ = fs::remove_file(&error_file);
    result
}
