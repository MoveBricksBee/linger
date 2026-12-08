//! Standalone Windows GUI executable embedded at build time. The desktop can
//! replace its own executable while this small per-session guardian runs.
#![windows_subsystem = "windows"]
use std::{
    env,
    ffi::c_void,
    fs,
    io::{self, Write},
    mem::size_of,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
};

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    min_working_set: usize,
    max_working_set: usize,
    active_processes: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}
#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io_counters: [u64; 6],
    memory_limits_and_peaks: [usize; 4],
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(security: *const c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        job: *mut c_void,
        class: u32,
        limits: *const ExtendedLimits,
        size: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
}

fn run(boot: &Path, node: &Path, broker: &Path, name: &str) -> io::Result<()> {
    // A losing concurrent launch never creates an SDK or changes owner.json.
    let _lease = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(boot.with_file_name("owner.lock"))?;
    let config = fs::read(boot)?;
    let name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = ExtendedLimits::default();
    limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            9,
            &limits,
            size_of::<ExtendedLimits>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut child = Command::new(node)
        .arg(broker)
        .env_remove("NODE_OPTIONS")
        .creation_flags(0x0800_0000)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| {
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Node waits for EOF before it can spawn the SDK or start any tools.
        child.stdin.take().unwrap().write_all(&config)?;
        fs::remove_file(boot)?;
        child.wait()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // A forcibly stopped broker cannot unlink its descriptor. This guardian
    // still holds the session lease, so no replacement can have published yet.
    let _ = fs::remove_file(boot.with_file_name("owner.json"));
    result
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() != 4 {
        std::process::exit(2);
    }
    let boot = Path::new(&args[0]);
    if let Err(error) = run(
        boot,
        Path::new(&args[1]),
        Path::new(&args[2]),
        &args[3].to_string_lossy(),
    ) {
        let _ = fs::write(boot.with_extension("json.error"), error.to_string());
        let _ = fs::remove_file(boot);
        std::process::exit(1);
    }
}
