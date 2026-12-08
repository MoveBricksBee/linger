//! 把一句用户输入打进已经开着的 Grok 终端。
//!
//! 外部 CLI 没有挂 `wait_for_user_input` 时，再 `session/load` 会另起一只 agent。
//! 这里按工作区找到那只 `grok.exe`，往它的控制台输入缓冲写按键。

#[cfg(windows)]
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveProc {
    pub pid: u32,
    pub cwd: String,
}

pub fn normalize_cwd(path: &str) -> String {
    path.trim()
        .trim_end_matches(['/', '\\'])
        .replace('\\', "/")
        .to_lowercase()
}

/// 工作区上恰好一只 Grok 才返回它。没有、或有多只，都拒绝，避免打进旁边的窗口。
pub fn pick_terminal(workspace: &str, procs: &[LiveProc]) -> Result<u32, String> {
    let want = normalize_cwd(workspace);
    if want.is_empty() {
        return Err("缺少工作区路径".into());
    }
    let hits: Vec<&LiveProc> = procs
        .iter()
        .filter(|proc| cwd_matches(&want, &proc.cwd))
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.pid),
        [] => Err(format!("没有找到工作区 {workspace} 上正在运行的 Grok 终端")),
        many => Err(format!(
            "工作区 {workspace} 上有 {} 个 Grok 终端，没有唯一的当前窗口",
            many.len()
        )),
    }
}

pub fn terminal_pid_for_workspace(workspace: &str) -> Result<u32, String> {
    pick_terminal(workspace, &grok_processes())
}

/// 运行中的 Linger 不能把自己的控制台拆掉，所以另起一个短命进程去挂目标控制台。
pub fn inject_prompt(pid: u32, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("没有可发送的内容".into());
    }
    if pid == 0 {
        return Err("Grok 终端进程号无效".into());
    }
    let path = std::env::temp_dir().join(format!(
        "linger-grok-prompt-{}-{}.txt",
        pid,
        crate::store::now_ms()
    ));
    std::fs::write(&path, text).map_err(|err| format!("写注入文本失败: {err}"))?;
    let exe = std::env::current_exe().map_err(|err| format!("找不到 linger: {err}"))?;
    let output = crate::commands::no_window_command(&exe)
        .arg("--inject-grok-prompt")
        .arg(pid.to_string())
        .arg(&path)
        .output()
        .map_err(|err| format!("启动注入进程失败: {err}"))?;
    let _ = std::fs::remove_file(&path);
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!(
            "没能把输入打进 Grok 终端（进程 {pid}，退出码 {}）",
            output.status.code().unwrap_or(-1)
        ))
    } else {
        Err(format!("没能把输入打进 Grok 终端：{detail}"))
    }
}

/// 在 `main` 最前面调用。不是这条命令就返回 `None`，让窗口照常起来。
pub fn inject_cli_from_args() -> Option<i32> {
    let mut args = std::env::args();
    let _exe = args.next();
    if args.next().as_deref() != Some("--inject-grok-prompt") {
        return None;
    }
    let Some(pid) = args.next().and_then(|raw| raw.parse::<u32>().ok()) else {
        eprintln!("用法: linger --inject-grok-prompt <pid> <utf8文件>");
        return Some(2);
    };
    let Some(path) = args.next() else {
        eprintln!("用法: linger --inject-grok-prompt <pid> <utf8文件>");
        return Some(2);
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("读注入文本失败: {err}");
            return Some(1);
        }
    };
    match inject_attached(pid, &text) {
        Ok(()) => Some(0),
        Err(err) => {
            eprintln!("{err}");
            Some(1)
        }
    }
}

pub fn inject_attached(pid: u32, text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        return inject_attached_win(pid, text);
    }
    #[cfg(target_os = "macos")]
    {
        return inject_attached_macos(pid, text);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (pid, text);
        Err("只有 Windows 上的 Grok 终端能接收输入".into())
    }
}

fn cwd_matches(workspace: &str, cwd: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        return crate::host::mac_paths_equal(workspace, cwd);
    }
    #[cfg(not(target_os = "macos"))]
    {
        normalize_cwd(workspace) == normalize_cwd(cwd)
    }
}

#[cfg(windows)]
fn inject_attached_win(pid: u32, text: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            return Err(format!("挂不上 Grok 终端 {pid}（错误 {}）", GetLastError()));
        }
        // encode_wide 不带结尾 NUL，CreateFileW 需要一个。
        let mut name: Vec<u16> = std::ffi::OsStr::new("CONIN$").encode_wide().collect();
        name.push(0);
        let handle = CreateFileW(
            name.as_ptr(),
            0x8000_0000 | 0x4000_0000,
            0x1 | 0x2,
            std::ptr::null_mut(),
            3,
            0,
            std::ptr::null_mut(),
        );
        if handle.is_null() || handle == INVALID_HANDLE {
            let err = GetLastError();
            FreeConsole();
            return Err(format!("打不开 Grok 终端输入（错误 {err}）"));
        }
        let records = key_records(text);
        let mut wrote: u32 = 0;
        let ok = WriteConsoleInputW(handle, records.as_ptr(), records.len() as u32, &mut wrote);
        let err = GetLastError();
        CloseHandle(handle);
        FreeConsole();
        if ok == 0 || wrote != records.len() as u32 {
            return Err(format!(
                "写入 Grok 终端失败（错误 {err}，写入 {wrote}/{}）",
                records.len()
            ));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn inject_attached_macos(pid: u32, text: &str) -> Result<(), String> {
    let tty = tty_of_pid(pid)?;
    let Some(device) = tty_device(&tty) else {
        return Err(format!("Grok 终端 {pid} 没有可写的 tty"));
    };
    write_tty_input(&device, text)
}

/// `ps -o tty=` 的一列。`??` 表示没有终端。
pub fn tty_device(ps_tty: &str) -> Option<String> {
    let tty = ps_tty.trim();
    if tty.is_empty() || tty == "??" || tty == "-" {
        return None;
    }
    if let Some(rest) = tty.strip_prefix("/dev/") {
        if rest.is_empty() {
            return None;
        }
        return Some(tty.to_string());
    }
    Some(format!("/dev/{tty}"))
}

pub fn command_is_grok(command: &str) -> bool {
    let token = command.split_whitespace().next().unwrap_or("");
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    base == "grok"
}

pub struct PsProc {
    pub pid: u32,
    pub tty: String,
    pub command: String,
}

/// `ps -axww -o pid=,tty=,command=`
pub fn parse_ps_pid_tty_command(text: &str) -> Vec<PsProc> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((pid_text, rest)) = trimmed.split_once(|ch: char| ch.is_whitespace()) else {
            continue;
        };
        let Ok(pid) = pid_text.trim().parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let rest = rest.trim_start();
        let Some((tty, command)) = rest.split_once(|ch: char| ch.is_whitespace()) else {
            continue;
        };
        let command = command.trim();
        if command.is_empty() {
            continue;
        }
        out.push(PsProc {
            pid,
            tty: tty.to_string(),
            command: command.to_string(),
        });
    }
    out
}

/// `lsof -F` 里 `n` 开头的那一行是 cwd。
pub fn cwd_from_lsof(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if let Some(path) = line.strip_prefix('n') {
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

const KEY_EVENT: u16 = 0x0001;
const VK_RETURN: u16 = 0x0D;
const SHIFT_PRESSED: u32 = 0x0010;
const INVALID_HANDLE: *mut core::ffi::c_void = -1isize as *mut core::ffi::c_void;

#[repr(C)]
struct KeyEvent {
    key_down: i32,
    repeat: u16,
    vk: u16,
    scan: u16,
    ch: u16,
    control: u32,
}

#[repr(C)]
struct InputRecord {
    event_type: u16,
    pad: u16,
    key: KeyEvent,
}

fn key_records(text: &str) -> Vec<InputRecord> {
    let mut records = Vec::new();
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            records.push(key_event(1, VK_RETURN, '\r', SHIFT_PRESSED));
            records.push(key_event(0, VK_RETURN, '\r', SHIFT_PRESSED));
            continue;
        }
        records.push(key_event(1, 0, ch, 0));
        records.push(key_event(0, 0, ch, 0));
    }
    records.push(key_event(1, VK_RETURN, '\r', 0));
    records.push(key_event(0, VK_RETURN, '\r', 0));
    records
}

fn key_event(down: i32, vk: u16, ch: char, control: u32) -> InputRecord {
    InputRecord {
        event_type: KEY_EVENT,
        pad: 0,
        key: KeyEvent {
            key_down: down,
            repeat: 1,
            vk,
            scan: 0,
            ch: ch as u16,
            control,
        },
    }
}

#[cfg(windows)]
fn grok_processes() -> Vec<LiveProc> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(0x2, 0);
        if snap.is_null() || snap == INVALID_HANDLE {
            return Vec::new();
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut found = Vec::new();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let name = wide_prefix(&entry.exe);
                if name.eq_ignore_ascii_case("grok.exe") {
                    if let Some(cwd) = process_cwd(entry.pid) {
                        found.push(LiveProc {
                            pid: entry.pid,
                            cwd,
                        });
                    }
                }
                entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(target_os = "macos")]
fn grok_processes() -> Vec<LiveProc> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,tty=,command="])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found = Vec::new();
    for row in parse_ps_pid_tty_command(&text) {
        if !command_is_grok(&row.command) {
            continue;
        }
        if let Some(cwd) = process_cwd_macos(row.pid) {
            found.push(LiveProc { pid: row.pid, cwd });
        }
    }
    found
}

#[cfg(target_os = "macos")]
fn process_cwd_macos(pid: u32) -> Option<String> {
    let output = std::process::Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    cwd_from_lsof(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
fn tty_of_pid(pid: u32) -> Result<String, String> {
    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "tty="])
        .output()
        .map_err(|error| format!("查 Grok 终端失败: {error}"))?;
    if !output.status.success() {
        return Err(format!("没有找到 Grok 终端进程 {pid}"));
    }
    let tty = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if tty_device(&tty).is_none() {
        return Err(format!("Grok 终端 {pid} 没有可写的 tty"));
    }
    Ok(tty)
}

#[cfg(target_os = "macos")]
fn write_tty_input(device: &str, text: &str) -> Result<(), String> {
    use std::ffi::CString;
    use std::io::Error;
    const O_RDWR: i32 = 2;
    const O_NOCTTY: i32 = 0x20000;
    const TIOCSTI: u64 = 0x80017472;
    extern "C" {
        fn open(path: *const i8, flags: i32, ...) -> i32;
        fn close(fd: i32) -> i32;
        fn ioctl(fd: i32, request: u64, arg: *const u8) -> i32;
    }
    let path = CString::new(device).map_err(|_| format!("tty 路径无效: {device}"))?;
    let fd = unsafe { open(path.as_ptr(), O_RDWR | O_NOCTTY) };
    if fd < 0 {
        return Err(format!(
            "打不开 Grok 终端 {device}（{}）",
            Error::last_os_error()
        ));
    }
    let mut bytes = text.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") && !bytes.ends_with(b"\r") {
        bytes.push(b'\r');
    }
    for byte in bytes {
        let value = byte;
        let rc = unsafe { ioctl(fd, TIOCSTI, &value) };
        if rc != 0 {
            let error = Error::last_os_error();
            unsafe { close(fd) };
            return Err(format!(
                "没法把按键写进这个 Grok 终端（{error}）。系统不允许往别人的终端输入，这次没有申请辅助功能。"
            ));
        }
    }
    unsafe { close(fd) };
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn grok_processes() -> Vec<LiveProc> {
    Vec::new()
}

#[cfg(windows)]
fn process_cwd(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(0x1000 | 0x0010, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut pbi: ProcessBasicInformation = std::mem::zeroed();
        let mut len: u32 = 0;
        let status = NtQueryInformationProcess(
            handle,
            0,
            &mut pbi as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut len,
        );
        if status != 0 || pbi.peb.is_null() {
            CloseHandle(handle);
            return None;
        }
        let mut params: *mut core::ffi::c_void = std::ptr::null_mut();
        if ReadProcessMemory(
            handle,
            pbi.peb.wrapping_add(0x20),
            &mut params as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<*mut core::ffi::c_void>(),
            std::ptr::null_mut(),
        ) == 0
            || params.is_null()
        {
            CloseHandle(handle);
            return None;
        }
        let mut us: UnicodeString = std::mem::zeroed();
        if ReadProcessMemory(
            handle,
            params.wrapping_add(0x38) as *const u8,
            &mut us as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<UnicodeString>(),
            std::ptr::null_mut(),
        ) == 0
            || us.buffer.is_null()
            || us.length == 0
        {
            CloseHandle(handle);
            return None;
        }
        let chars = (us.length as usize) / 2;
        let mut buf = vec![0u16; chars];
        let ok = ReadProcessMemory(
            handle,
            us.buffer as *const u8,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            us.length as usize,
            std::ptr::null_mut(),
        );
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some(OsString::from_wide(&buf).to_string_lossy().into_owned())
    }
}

#[cfg(windows)]
fn wide_prefix(buf: &[u16]) -> String {
    let end = buf.iter().position(|ch| *ch == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    cnt_usage: u32,
    pid: u32,
    default_heap_id: usize,
    module_id: u32,
    threads: u32,
    parent_pid: u32,
    pri_class_base: i32,
    flags: u32,
    exe: [u16; 260],
}

#[cfg(windows)]
#[repr(C)]
struct ProcessBasicInformation {
    reserved1: *mut core::ffi::c_void,
    peb: *mut u8,
    reserved2: [*mut core::ffi::c_void; 2],
    pid: usize,
    reserved3: *mut core::ffi::c_void,
}

#[cfg(windows)]
#[repr(C)]
struct UnicodeString {
    length: u16,
    max_length: u16,
    pad: u32,
    buffer: *mut core::ffi::c_void,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(pid: u32) -> i32;
    fn FreeConsole() -> i32;
    fn GetLastError() -> u32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut core::ffi::c_void,
        disposition: u32,
        flags: u32,
        template: *mut core::ffi::c_void,
    ) -> *mut core::ffi::c_void;
    fn WriteConsoleInputW(
        handle: *mut core::ffi::c_void,
        buffer: *const InputRecord,
        length: u32,
        written: *mut u32,
    ) -> i32;
    fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut core::ffi::c_void;
    fn Process32FirstW(snap: *mut core::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snap: *mut core::ffi::c_void, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
    fn ReadProcessMemory(
        process: *mut core::ffi::c_void,
        base: *const u8,
        buffer: *mut core::ffi::c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
}

#[cfg(windows)]
#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process: *mut core::ffi::c_void,
        class: u32,
        info: *mut core::ffi::c_void,
        len: u32,
        retlen: *mut u32,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_terminal_matches_one_cwd_ignoring_slash_and_case() {
        let procs = vec![
            LiveProc {
                pid: 1,
                cwd: r"C:\lcc\workspace\hellome\".into(),
            },
            LiveProc {
                pid: 2,
                cwd: r"C:\lcc\workspace\empty\linger".into(),
            },
        ];
        assert_eq!(
            pick_terminal("C:/lcc/workspace/hellome", &procs).unwrap(),
            1
        );
    }

    #[test]
    fn pick_terminal_rejects_none_and_several() {
        let procs = vec![
            LiveProc {
                pid: 1,
                cwd: r"C:\lcc\workspace\hellome".into(),
            },
            LiveProc {
                pid: 2,
                cwd: r"C:\lcc\workspace\hellome\".into(),
            },
        ];
        assert!(pick_terminal("C:/other", &procs).is_err());
        assert!(pick_terminal("C:/lcc/workspace/hellome", &procs).is_err());
    }

    #[test]
    fn ps_lines_pick_grok_and_a_tty() {
        let text = "\
  9 ttys001 /opt/homebrew/bin/grok
  10 ?? /usr/bin/ruby
  11 ttys002 grok agent
  12 ttys003 /opt/homebrew/bin/grok-bot
";
        let rows = parse_ps_pid_tty_command(text);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].pid, 9);
        assert!(command_is_grok(&rows[0].command));
        assert!(!command_is_grok(&rows[1].command));
        assert!(command_is_grok(&rows[2].command));
        assert!(!command_is_grok(&rows[3].command));
        assert_eq!(tty_device(&rows[0].tty).as_deref(), Some("/dev/ttys001"));
        assert!(tty_device("??").is_none());
        assert_eq!(
            cwd_from_lsof("p9\nfcwd\nn/private/tmp/proj\n").as_deref(),
            Some("/private/tmp/proj")
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "creates an owned real Windows console; run explicitly for terminal input acceptance"]
    fn inject_attached_delivers_a_line_to_a_console_reader() {
        let dir = std::env::temp_dir().join(format!(
            "linger-inject-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ready = dir.join("ready.txt");
        let out = dir.join("out.txt");
        let script = dir.join("reader.py");
        std::fs::write(
            &script,
            format!(
                "from pathlib import Path\nPath({}).write_text('ready', encoding='utf-8')\nimport sys\nline = sys.stdin.readline()\nPath({}).write_text(line, encoding='utf-8')\n",
                serde_json::to_string(&ready.to_string_lossy()).unwrap(),
                serde_json::to_string(&out.to_string_lossy()).unwrap(),
            ),
        )
        .unwrap();
        let reader = spawn_console_python(&script);
        // A cold Python start may exceed 2.5s while a Windows build is active.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(ready.exists(), "reader never ready: {}", dir.display());
        inject_attached(reader.pid, "rust-inject").expect("inject");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !out.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let got = std::fs::read_to_string(&out).unwrap_or_default();
        assert!(got.starts_with("rust-inject"), "got {got:?}");
    }

    /// Rust 的 `Command` 会带上 `STARTF_USESTDHANDLES`，子进程读不到新控制台。
    #[cfg(windows)]
    fn spawn_console_python(script: &std::path::Path) -> ConsoleReader {
        use std::os::windows::ffi::OsStrExt;
        #[repr(C)]
        struct StartupInfoW {
            cb: u32,
            reserved: *mut u16,
            desktop: *mut u16,
            title: *mut u16,
            x: u32,
            y: u32,
            x_size: u32,
            y_size: u32,
            x_count: u32,
            y_count: u32,
            fill: u32,
            flags: u32,
            show_window: u16,
            reserved2: u16,
            reserved3: *mut u8,
            stdin: *mut core::ffi::c_void,
            stdout: *mut core::ffi::c_void,
            stderr: *mut core::ffi::c_void,
        }
        #[repr(C)]
        struct ProcessInformation {
            process: *mut core::ffi::c_void,
            thread: *mut core::ffi::c_void,
            pid: u32,
            tid: u32,
        }
        extern "system" {
            fn CreateProcessW(
                app: *const u16,
                cmd: *mut u16,
                process_attrs: *mut core::ffi::c_void,
                thread_attrs: *mut core::ffi::c_void,
                inherit: i32,
                flags: u32,
                env: *mut core::ffi::c_void,
                cwd: *const u16,
                startup: *mut StartupInfoW,
                info: *mut ProcessInformation,
            ) -> i32;
        }
        let mut cmd: Vec<u16> = std::ffi::OsStr::new(&format!("python \"{}\"", script.display()))
            .encode_wide()
            .collect();
        cmd.push(0);
        let mut startup: StartupInfoW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<StartupInfoW>() as u32;
        startup.flags = 1; // STARTF_USESHOWWINDOW; keep the test console hidden.
        let mut info: ProcessInformation = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0x0000_0010,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut startup,
                &mut info,
            )
        };
        assert!(ok != 0, "CreateProcess python failed");
        unsafe {
            super::CloseHandle(info.thread);
        }
        ConsoleReader { process: info.process, pid: info.pid }
    }

    #[cfg(windows)]
    struct ConsoleReader {
        process: *mut core::ffi::c_void,
        pid: u32,
    }

    #[cfg(windows)]
    impl Drop for ConsoleReader {
        fn drop(&mut self) {
            use windows::Win32::{
                Foundation::HANDLE,
                System::Threading::{TerminateProcess, WaitForSingleObject},
            };
            unsafe {
                let process = HANDLE(self.process);
                // Own only this reader; failed assertions must not leave it parked.
                let _ = TerminateProcess(process, 1);
                WaitForSingleObject(process, 5000);
                super::CloseHandle(self.process);
            }
        }
    }
}
