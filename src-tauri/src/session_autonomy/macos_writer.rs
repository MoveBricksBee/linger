//! A launchd job gets its own kernel resource coalition. Unlike a process
//! group, the coalition is inherited even by double-forked or setsid children.
//! Use kernel counters as proof; PID enumeration is only for signalling.
use serde::{Deserialize, Serialize};
use std::{
    ffi::{c_char, c_int, c_void, OsString},
    fs::{self, DirBuilder, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const PREFIX: &str = "MacLingerWriter-v1:";
const CONFIG_LIMIT: usize = 2 * 1024 * 1024;
const ESRCH: i32 = 3;
const SIGKILL: i32 = 9;

extern "C" {
    fn proc_listallpids(buffer: *mut c_void, size: c_int) -> c_int;
    fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, size: c_int)
        -> c_int;
    fn getsockopt(
        fd: c_int,
        level: c_int,
        option: c_int,
        value: *mut c_void,
        len: *mut u32,
    ) -> c_int;
    fn sysctlbyname(
        name: *const c_char,
        old: *mut c_void,
        size: *mut usize,
        new: *mut c_void,
        len: usize,
    ) -> c_int;
    fn arc4random_buf(buf: *mut c_void, size: usize);
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[derive(Clone, Debug)]
struct Scope {
    boot: String,
    coalition: u64,
    nonce: String,
}
impl Scope {
    fn parse(value: &str) -> Result<Self, String> {
        let mut parts = value
            .strip_prefix(PREFIX)
            .ok_or("invalid_macos_writer_scope")?
            .split(':');
        let boot = parts
            .next()
            .filter(|b| valid_boot(b))
            .ok_or("invalid_macos_writer_boot")?
            .to_owned();
        let coalition = parts
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|id| *id > 1)
            .ok_or("invalid_macos_writer_coalition")?;
        let nonce = parts
            .next()
            .filter(|v| v.len() == 24 && v.bytes().all(|c| c.is_ascii_hexdigit()))
            .ok_or("invalid_macos_writer_nonce")?
            .to_owned();
        if parts.next().is_some() {
            return Err("invalid_macos_writer_scope".into());
        }
        Ok(Self {
            boot,
            coalition,
            nonce,
        })
    }
    fn name(&self) -> String {
        format!("{PREFIX}{}:{}:{}", self.boot, self.coalition, self.nonce)
    }
}
fn valid_boot(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
pub fn boot_id() -> Result<String, String> {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    let rc = unsafe {
        sysctlbyname(
            b"kern.bootsessionuuid\0".as_ptr().cast(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    let id = std::str::from_utf8(&buf)
        .unwrap_or_default()
        .trim_end_matches('\0');
    if rc != 0 || len != 37 || !valid_boot(id) {
        return Err("macos_writer_boot_id_unavailable".into());
    }
    Ok(id.to_ascii_lowercase())
}
pub fn rebooted_since(value: &str) -> bool {
    valid_boot(value) && boot_id().is_ok_and(|now| !now.eq_ignore_ascii_case(value))
}
fn nonce() -> String {
    let mut buf = [0u8; 12];
    unsafe {
        arc4random_buf(buf.as_mut_ptr().cast(), buf.len());
    }
    buf.iter().map(|n| format!("{n:02x}")).collect()
}
fn lookup(symbol: &[u8]) -> *mut c_void {
    // RTLD_DEFAULT on Darwin. Resolve private SPI at runtime so an unavailable
    // SPI cannot prevent Linger from opening or masquerade as a positive proof.
    unsafe { dlsym((-2isize) as *mut c_void, symbol.as_ptr().cast()) }
}
pub fn available() -> bool {
    !lookup(b"proc_signal_with_audittoken\0").is_null()
        && !lookup(b"coalition_info_resource_usage\0").is_null()
        && boot_id().is_ok()
        && coalition(std::process::id() as i32).is_ok()
}
fn coalition(pid: i32) -> Result<u64, String> {
    let mut info = [0u64; 5]; // XNU proc_pidcoalitioninfo
    let size = std::mem::size_of_val(&info) as c_int;
    let n = unsafe { proc_pidinfo(pid, 20, 0, info.as_mut_ptr().cast(), size) };
    if n != size || info[0] <= 1 {
        return Err("macos_writer_coalition_unavailable".into());
    }
    Ok(info[0])
}
fn count(id: u64) -> Result<u64, String> {
    let symbol = lookup(b"coalition_info_resource_usage\0");
    if symbol.is_null() {
        return Err("macos_writer_count_unavailable".into());
    }
    let usage: unsafe extern "C" fn(u64, *mut c_void, usize) -> c_int =
        unsafe { std::mem::transmute(symbol) };
    let mut out = [0u64; 128];
    out[0] = u64::MAX;
    out[1] = u64::MAX;
    let rc = unsafe { usage(id, out.as_mut_ptr().cast(), std::mem::size_of_val(&out)) };
    if rc == -1 && io::Error::last_os_error().raw_os_error() == Some(ESRCH) {
        return Ok(0);
    }
    if rc != 0 || out[0] == 0 || out[0] == u64::MAX || out[1] == u64::MAX {
        return Err("macos_writer_count_unavailable".into());
    }
    out[0]
        .checked_sub(out[1])
        .ok_or("macos_writer_count_invalid".into())
}
pub fn is_scope(name: &str) -> bool {
    name.starts_with(PREFIX)
}
pub fn drained(name: &str) -> Result<bool, String> {
    let scope = Scope::parse(name)?;
    if boot_id()? != scope.boot {
        return Ok(true);
    }
    Ok(count(scope.coalition)? == 0)
}

fn peer_pid(socket: &UnixStream) -> Result<i32, String> {
    let mut pid = 0i32;
    let mut len = std::mem::size_of_val(&pid) as u32;
    // SOL_LOCAL / LOCAL_PEERPID (sys/un.h)
    let rc = unsafe {
        getsockopt(
            socket.as_raw_fd(),
            0,
            2,
            (&mut pid as *mut i32).cast(),
            &mut len,
        )
    };
    if rc != 0 || len != 4 || pid <= 1 {
        return Err("macos_writer_peer_unavailable".into());
    }
    Ok(pid)
}

#[derive(Default)]
#[repr(C)]
struct ProcessIdentity {
    uuid: [u8; 16],
    unique_id: u64,
    parent_unique_id: u64,
    pid_version: u32,
    parent_pid_version: u32,
    reserved: [u64; 2],
}

fn process_identity(pid: i32) -> Option<ProcessIdentity> {
    let mut identity = ProcessIdentity::default();
    let size = std::mem::size_of_val(&identity) as c_int;
    // XNU PROC_PIDUNIQIDENTIFIERINFO.
    let read = unsafe {
        proc_pidinfo(
            pid,
            17,
            0,
            (&mut identity as *mut ProcessIdentity).cast(),
            size,
        )
    };
    (read == size && identity.pid_version != 0).then_some(identity)
}

pub fn owner_stamp() -> Result<(u32, u64), String> {
    let pid = std::process::id();
    let identity = process_identity(pid as i32).ok_or("macos_writer_identity_unavailable")?;
    Ok((pid, identity.unique_id))
}

fn signal_members(scope: &Scope, except: i32) {
    let symbol = lookup(b"proc_signal_with_audittoken\0");
    if symbol.is_null() {
        return;
    }
    let signal: unsafe extern "C" fn(*const u32, c_int) -> c_int =
        unsafe { std::mem::transmute(symbol) };
    let estimated = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    let mut pids = vec![0i32; (estimated.max(0) as usize + 256).min(1_048_576)];
    let total = unsafe {
        proc_listallpids(
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(pids.as_slice()) as c_int,
        )
    };
    let n = (total.max(0) as usize).min(pids.len());
    for &pid in &pids[..n] {
        if pid <= 1 || pid == except || coalition(pid).ok() != Some(scope.coalition) {
            continue;
        }
        let Some(identity) = process_identity(pid) else {
            continue;
        };
        if coalition(pid).ok() != Some(scope.coalition) {
            continue;
        }
        let mut token = [0u32; 8];
        token[5] = pid as u32;
        token[7] = identity.pid_version;
        // XNU checks the pidversion atomically when signalling; never use kill(pid).
        unsafe {
            signal(token.as_ptr(), SIGKILL);
        }
    }
}
fn wait_drain(scope: &Scope, except: i32) -> bool {
    if boot_id().ok().as_deref() != Some(scope.boot.as_str())
        || coalition(std::process::id() as i32).ok().is_none()
    {
        return false;
    }
    let self_is_member = except != 0 && coalition(except).ok() == Some(scope.coalition);
    let limit = u64::from(self_is_member);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match count(scope.coalition) {
            Ok(active) if active <= limit => return true,
            Ok(_) => signal_members(scope, except),
            Err(_) => return false,
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(35));
    }
}
fn launchctl(args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let mut child = Command::new("/bin/launchctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() {
                Ok(())
            } else {
                Err("macos_writer_launchctl_rejected".into())
            };
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err("macos_writer_launchctl_timeout".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}
struct Cleanup {
    label: String,
    dir: PathBuf,
    armed: bool,
}
impl Cleanup {
    fn new(nonce: &str) -> Self {
        Self {
            label: format!("com.linger.writer.{nonce}"),
            dir: Path::new("/private/tmp").join(format!("linger-w-{nonce}")),
            armed: true,
        }
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = fs::remove_dir_all(&self.dir);
        let _ = launchctl(&["remove".as_ref(), self.label.as_ref()]);
    }
}

pub fn stop_background(name: &str) -> Result<bool, String> {
    let scope = Scope::parse(name)?;
    if boot_id()? != scope.boot || count(scope.coalition)? == 0 {
        return Ok(true);
    }
    let stopped = wait_drain(&scope, 0);
    if stopped {
        drop(Cleanup::new(&scope.nonce));
    }
    Ok(stopped)
}

#[derive(Serialize, Deserialize)]
pub enum Io {
    Rpc,
    Check { output: PathBuf, errors: PathBuf },
    Background { input: PathBuf },
}
#[derive(Serialize, Deserialize)]
struct Config {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
    io: Io,
    scope: String,
}
pub struct Process {
    scope: Scope,
    control: UnixStream,
    io: Option<UnixStream>,
    status: Receiver<io::Result<ExitStatus>>,
    exit: Option<ExitStatus>,
    cleanup: Option<Cleanup>,
    stopped: bool,
}

struct Started {
    scope: Scope,
    control: UnixStream,
    io: Option<UnixStream>,
    cleanup: Cleanup,
}

pub fn launch_background(
    command: &Command,
    input: PathBuf,
    publish: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut started = Process::start(command, Io::Background { input }, publish)?;
    // LOCAL_PEERPID requires the controller to stay connected until the
    // worker has authenticated it. Transfer cleanup only after spawn succeeds.
    started
        .control
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new((&started.control).take(4096))
        .read_line(&mut reply)
        .map_err(|e| format!("静默引擎启动握手失败：{e}"))?;
    let status: Result<(), String> =
        serde_json::from_str(&reply).map_err(|_| "静默引擎启动握手未完成".to_string())?;
    status.map_err(|e| format!("静默引擎未启动：{e}"))?;
    started.cleanup.armed = false;
    Ok(())
}

fn accept(listener: &UnixListener, deadline: Instant) -> Result<UnixStream, String> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                // Darwin may inherit O_NONBLOCK from the listener.
                stream.set_nonblocking(false).map_err(|e| e.to_string())?;
                return Ok(stream);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(e) => return Err(format!("macos_writer_connect: {e}")),
        }
    }
}

fn stage_background_owner(exe: &Path, dir: &Path) -> Result<PathBuf, String> {
    if let Some(bundle) = exe
        .ancestors()
        .nth(3)
        .filter(|root| exe.parent() == Some(root.join("Contents/MacOS").as_path()))
    {
        // The signature of a bundled executable also seals Info.plist and
        // resources. Keep them together. cp -c uses a clone on APFS.
        let copy = dir.join("session-owner.app");
        let output = Command::new("/bin/cp")
            .arg("-cR")
            .arg(bundle)
            .arg(&copy)
            .output()
            .map_err(|e| format!("macos_writer_stage_owner: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "macos_writer_stage_owner: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        return Ok(copy.join(exe.strip_prefix(bundle).unwrap()));
    }
    let copy = dir.join("session-owner");
    fs::copy(exe, &copy).map_err(|e| format!("macos_writer_stage_owner: {e}"))?;
    Ok(copy)
}

impl Process {
    fn start(
        command: &Command,
        mode: Io,
        publish: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<Started, String> {
        if !available() {
            return Err("macos_writer_proof_unavailable".into());
        }
        let boot = boot_id()?;
        let nonce = nonce();
        let mut cleanup = Cleanup::new(&nonce);
        cleanup.armed = false;
        DirBuilder::new()
            .mode(0o700)
            .create(&cleanup.dir)
            .map_err(|e| e.to_string())?;
        cleanup.armed = true;
        let socket = cleanup.dir.join("control.sock");
        let listener = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        // A cargo test binary uses libtest's main and cannot run the child entry point.
        #[cfg(test)]
        let exe = std::env::var_os("LINGER_MAC_WRITER_TEST_HOST")
            .map(PathBuf::from)
            .unwrap_or(exe);
        // A background session outlives the GUI and even the bundle it started
        // from. Give launchd a separate executable in the job's private dir so
        // retiring an old GUI build cannot target or remove its running owner.
        let exe = if matches!(mode, Io::Background { .. }) {
            stage_background_owner(&exe, &cleanup.dir)?
        } else {
            exe
        };
        let parent = std::process::id().to_string();
        let child_errors = cleanup.dir.join("child.err");
        launchctl(&[
            "submit".as_ref(),
            "-l".as_ref(),
            cleanup.label.as_ref(),
            "-e".as_ref(),
            child_errors.as_os_str(),
            "--".as_ref(),
            exe.as_os_str(),
            "--mac-writer-child".as_ref(),
            socket.as_os_str(),
            parent.as_ref(),
        ])?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut control = accept(&listener, deadline)?;
        let pid = peer_pid(&control).map_err(|e| format!("{e}: worker control"))?;
        let own = coalition(std::process::id() as i32)?;
        let id = coalition(pid)?;
        if id == own || count(id)? != 1 {
            return Err("macos_writer_coalition_not_exclusive".into());
        }
        let scope = Scope {
            boot,
            coalition: id,
            nonce,
        };
        let name = scope.name();
        let mut env: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
        for (k, v) in command.get_envs() {
            if let Some(value) = v {
                env.insert(k.into(), value.into());
            } else {
                env.remove(k);
            }
        }
        let rpc = matches!(&mode, Io::Rpc);
        let config = Config {
            program: command.get_program().into(),
            args: command.get_args().map(OsString::from).collect(),
            env: env.into_iter().collect(),
            cwd: command
                .get_current_dir()
                .map(Path::to_path_buf)
                .map(Ok)
                .unwrap_or_else(std::env::current_dir)
                .map_err(|e| e.to_string())?,
            io: mode,
            scope: name.clone(),
        };
        let bytes = serde_json::to_vec(&config).map_err(|e| e.to_string())?;
        if bytes.len() > CONFIG_LIMIT {
            return Err("macos_writer_config_too_large".into());
        }
        publish(&name)?; // No command can start until the durable scope exists.
        control
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        control
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .and_then(|_| control.write_all(&bytes))
            .map_err(|e| format!("macos_writer_send_config: {e}"))?;
        let io = if rpc {
            let diagnose = |error: String| {
                let details = fs::read_to_string(&child_errors).unwrap_or_default();
                if details.is_empty() {
                    error
                } else {
                    format!("{error}: {}", details.chars().take(400).collect::<String>())
                }
            };
            let mut stream = accept(&listener, deadline).map_err(&diagnose)?;
            let peer = peer_pid(&stream).map_err(|e| diagnose(format!("{e}: worker RPC")))?;
            if peer != pid {
                return Err(diagnose(format!(
                    "macos_writer_peer_changed ({pid} -> {peer})"
                )));
            }
            // Authenticate the worker while it still owns both connections.
            // Darwin may report the inherited descriptor's effective peer
            // once the engine has taken over this connection.
            stream.write_all(&[1]).map_err(|e| e.to_string())?;
            Some(stream)
        } else {
            None
        };
        Ok(Started {
            scope,
            control,
            io,
            cleanup,
        })
    }

    pub fn spawn(
        command: &Command,
        mode: Io,
        publish: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<Self, String> {
        let Started {
            scope,
            control,
            io,
            cleanup,
        } = Self::start(command, mode, publish)?;
        let mut reader = control.try_clone().map_err(|e| e.to_string())?;
        let (send, status) = mpsc::channel();
        thread::spawn(move || {
            let mut raw = [0; 4];
            let _ = send.send(
                reader
                    .read_exact(&mut raw)
                    .map(|_| ExitStatus::from_raw(i32::from_be_bytes(raw))),
            );
        });
        Ok(Self {
            scope,
            control,
            io,
            status,
            exit: None,
            cleanup: Some(cleanup),
            stopped: false,
        })
    }
    pub fn take_io(&mut self) -> Result<(UnixStream, UnixStream), String> {
        let stream = self.io.take().ok_or("macos_writer_rpc_stream_missing")?;
        let reader = stream.try_clone().map_err(|e| e.to_string())?;
        Ok((stream, reader))
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.exit.is_some() {
            return Ok(self.exit);
        }
        match self.status.try_recv() {
            Ok(result) => {
                self.exit = Some(result?);
                Ok(self.exit)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "macos writer host disconnected",
            )),
        }
    }
    pub fn stop_and_confirm(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        let _ = self.control.shutdown(Shutdown::Both);
        self.cleanup.take();
        self.stopped = wait_drain(&self.scope, 0);
        self.stopped
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.stop_and_confirm();
    }
}

pub fn child_from_args() -> Option<Result<(), String>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some("--mac-writer-child".as_ref()) {
        return None;
    }
    Some((|| {
        let socket = PathBuf::from(args.next().ok_or("macos_writer_socket_missing")?);
        let parent: i32 = args
            .next()
            .and_then(|s| s.to_str().and_then(|s| s.parse().ok()))
            .ok_or("macos_writer_parent_missing")?;
        child_run(&socket, parent)
    })())
}
fn child_run(socket: &Path, parent: i32) -> Result<(), String> {
    let mut control = UnixStream::connect(socket).map_err(|e| e.to_string())?;
    control
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|e| e.to_string())?;
    let mut size = [0; 4];
    control.read_exact(&mut size).map_err(|e| e.to_string())?;
    // Darwin's peer PID reflects the owner of the accepted socket. Wait
    // for the parent to use that socket before checking its identity.
    if peer_pid(&control)? != parent {
        return Err("macos_writer_parent_changed".into());
    }
    let n = u32::from_be_bytes(size) as usize;
    if n == 0 || n > CONFIG_LIMIT {
        return Err("macos_writer_config_invalid".into());
    }
    let mut buf = vec![0; n];
    control.read_exact(&mut buf).map_err(|e| e.to_string())?;
    let cfg: Config = serde_json::from_slice(&buf).map_err(|e| e.to_string())?;
    let scope = Scope::parse(&cfg.scope)?;
    let me = std::process::id() as i32;
    if coalition(me)? != scope.coalition || boot_id()? != scope.boot {
        return Err("macos_writer_scope_changed".into());
    }
    let mut command = Command::new(cfg.program);
    command
        .args(cfg.args)
        .current_dir(cfg.cwd)
        .env_clear()
        .envs(cfg.env);
    match cfg.io {
        Io::Rpc => {
            let mut stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|e| e.to_string())?;
            let mut ready = [0];
            stream.read_exact(&mut ready).map_err(|e| e.to_string())?;
            if peer_pid(&stream)? != parent {
                return Err("macos_writer_parent_changed".into());
            }
            if ready != [1] {
                return Err("macos_writer_rpc_handshake_failed".into());
            }
            stream.set_read_timeout(None).map_err(|e| e.to_string())?;
            let input: OwnedFd = stream.try_clone().map_err(|e| e.to_string())?.into();
            let output: OwnedFd = stream.into();
            command.stdin(input).stdout(output).stderr(Stdio::null());
        }
        Io::Check { output, errors } => {
            command
                .stdin(Stdio::null())
                .stdout(File::create(output).map_err(|e| e.to_string())?)
                .stderr(File::create(errors).map_err(|e| e.to_string())?);
        }
        Io::Background { input } => return run_background(command, input, &scope, me, control),
    }
    control.set_read_timeout(None).map_err(|e| e.to_string())?;
    let mut watch = control.try_clone().map_err(|e| e.to_string())?;
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    drop(command); // Do not hold the engine's RPC endpoint open.
    let disconnect_scope = scope.clone();
    let watchdog = thread::spawn(move || {
        let _ = watch.read(&mut [0u8; 1]);
        // If the parent disappears, clean even children that left our group.
        wait_drain(&disconnect_scope, me);
        drop(Cleanup::new(&disconnect_scope.nonce));
        std::process::exit(0);
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    if !wait_drain(&scope, me) {
        return Err("macos_writer_descendants_unsettled".into());
    }
    let result = control
        .write_all(&status.into_raw().to_be_bytes())
        .map_err(|e| e.to_string());
    let _ = watchdog.join();
    result
}

fn run_background(
    command: Command,
    input: PathBuf,
    scope: &Scope,
    me: i32,
    mut control: UnixStream,
) -> Result<(), String> {
    let _cleanup = Cleanup::new(&scope.nonce);
    let startup = spawn_background(command, &input);
    let status = startup.as_ref().map(|_| ()).map_err(ToString::to_string);
    let reply = serde_json::to_string(&status).map_err(|e| e.to_string())?;
    let acknowledged = writeln!(control, "{reply}");
    drop(control);
    let (_lease, mut child) = startup?;
    if acknowledged.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string());
    if !wait_drain(scope, me) {
        return Err("macos_writer_descendants_unsettled".into());
    }
    status.map(|_| ())
}

fn spawn_background(
    mut command: Command,
    input: &Path,
) -> Result<(File, std::process::Child), String> {
    // Keep the lease in the worker until its entire process tree has drained.
    let lease = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(input.with_file_name("owner.lock"))
        .map_err(|e| e.to_string())?;
    rustix::fs::flock(&lease, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|e| e.to_string())?;
    let bootstrap = File::open(input).map_err(|e| e.to_string())?;
    fs::remove_file(input).map_err(|e| e.to_string())?;
    let child = command
        .stdin(bootstrap)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok((lease, child))
}
