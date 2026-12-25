//! Mac 与 Windows 共用的纯判断。系统调用留在各自的 `cfg` 里。
//!
//! Windows 的路径、注册表和进程查找不走这里。

use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

pub fn os_label_of(os: &str) -> &str {
    match os {
        "macos" => "macos",
        "windows" => "windows",
        other => other,
    }
}

pub fn os_label() -> &'static str {
    os_label_of(std::env::consts::OS)
}

/// 比较两条 Mac 路径。打开和写入仍用原来的字符串。
pub fn mac_compare_key(path: &str) -> String {
    let mut value = path.trim().replace('\\', "/");
    while value.len() > 1 && value.ends_with('/') {
        value.pop();
    }
    value = value.to_lowercase();
    if let Some(folded) = fold_private_prefix(&value, "/private/tmp", "/tmp") {
        value = folded;
    } else if let Some(folded) = fold_private_prefix(&value, "/private/var", "/var") {
        value = folded;
    }
    value.nfd().collect()
}

pub fn mac_paths_equal(a: &str, b: &str) -> bool {
    mac_compare_key(a) == mac_compare_key(b)
}

/// Linger 自己的数据目录。`macos` 为假时只用 `APPDATA`，和 Windows 现在的落点一样。
pub fn linger_data_dir(appdata: Option<&Path>, home: Option<&Path>, macos: bool) -> Option<PathBuf> {
    if macos {
        return home.map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("com.linger.app")
        });
    }
    appdata.map(|root| root.join("com.linger.app"))
}

/// Cursor `storage.json`。非 Mac 仍是 `%APPDATA%/Cursor/User/globalStorage/storage.json`。
pub fn cursor_storage_json_path(
    appdata: Option<&Path>,
    home: Option<&Path>,
    macos: bool,
) -> Option<PathBuf> {
    let user = if macos {
        home.map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
        })?
    } else {
        appdata.map(|root| root.join("Cursor").join("User"))?
    };
    Some(user.join("globalStorage").join("storage.json"))
}

fn fold_private_prefix(value: &str, prefix: &str, replacement: &str) -> Option<String> {
    let rest = value.strip_prefix(prefix)?;
    if rest.is_empty() || rest.starts_with('/') {
        Some(format!("{replacement}{rest}"))
    } else {
        None
    }
}

pub fn cf_bundle_executable(plist_xml: &str) -> Option<String> {
    plist_string(plist_xml, "CFBundleExecutable")
}

fn plist_string(plist_xml: &str, name: &str) -> Option<String> {
    let key = format!("<key>{name}</key>");
    let at = plist_xml.find(&key)?;
    let rest = &plist_xml[at + key.len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    let name = rest[start..start + end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn app_bundle_version(executable: &Path) -> Option<String> {
    app_bundle_value(executable, "CFBundleShortVersionString")
        .or_else(|| app_bundle_value(executable, "CFBundleVersion"))
}

#[cfg(target_os = "macos")]
pub(crate) fn app_bundle_value(executable: &Path, key: &str) -> Option<String> {
    let bundle = app_bundle_of(executable)?;
    let text = read_plist_text(&bundle.join("Contents/Info.plist")).ok()??;
    plist_string(&text, key)
}

pub fn macos_bundle_candidates(home: Option<&Path>, app_file_name: &str) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/Applications").join(app_file_name)];
    if let Some(home) = home {
        out.push(home.join("Applications").join(app_file_name));
    }
    out
}

pub fn macos_executable_in_bundle(bundle: &Path, executable: &str) -> PathBuf {
    bundle.join("Contents").join("MacOS").join(executable)
}

pub fn is_app_translocation(path: &Path) -> bool {
    path.to_string_lossy().replace('\\', "/").contains("/AppTranslocation/")
}

/// `ps -axww -o pid=,command=` 里，可执行文件落在这份 `.app` 里的 pid。
/// `Contents/` 同时盖住主程序和 `Contents/Frameworks` 里的 Helper。
pub fn pids_in_bundle(ps_text: &str, bundle_file_name: &str) -> Vec<u32> {
    let marker = format!("/{bundle_file_name}/Contents/");
    let mut pids = Vec::new();
    for line in ps_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((pid_text, command)) = trimmed.split_once(|ch: char| ch.is_whitespace()) else {
            continue;
        };
        let Ok(pid) = pid_text.trim().parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        if command.replace('\\', "/").contains(&marker) {
            pids.push(pid);
        }
    }
    pids
}

pub fn find_macos_app_exe(candidates: &[PathBuf]) -> Result<PathBuf, String> {
    let mut tried = Vec::new();
    let mut convert_error = None;
    for bundle in candidates {
        tried.push(bundle.display().to_string());
        let plist_path = bundle.join("Contents").join("Info.plist");
        let text = match read_plist_text(&plist_path) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                convert_error = Some(error);
                continue;
            }
        };
        let Some(name) = cf_bundle_executable(&text) else {
            continue;
        };
        let exe = macos_executable_in_bundle(bundle, &name);
        if !exe.is_file() {
            continue;
        }
        if is_app_translocation(&exe) {
            return Err(
                "这个应用还在磁盘映像的临时目录里。请先把它拖进「应用程序」再打开。".into(),
            );
        }
        return Ok(exe);
    }
    if let Some(error) = convert_error {
        return Err(error);
    }
    Err(format!("没有找到应用：{}", tried.join(", ")))
}

enum PlistLoad {
    Xml(String),
    Convert,
}

/// 二进制 plist 以 `bplist` 开头，正文里也会出现 `CFBundleExecutable` 这几个 ASCII。
/// 那种文件要交给 `plutil`，不能当成 XML。
fn classify_plist(bytes: &[u8]) -> PlistLoad {
    if bytes.starts_with(b"bplist") {
        return PlistLoad::Convert;
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        if text.contains("<key>CFBundleExecutable</key>") {
            return PlistLoad::Xml(text.to_string());
        }
    }
    PlistLoad::Convert
}

fn read_plist_text(path: &Path) -> Result<Option<String>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    match classify_plist(&bytes) {
        PlistLoad::Xml(text) => Ok(Some(text)),
        PlistLoad::Convert => plist_via_plutil(path),
    }
}

fn plist_via_plutil(path: &Path) -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("plutil")
            .args(["-convert", "xml1", "-o", "-"])
            .arg(path)
            .output()
            .map_err(|error| format!("plutil 转换 Info.plist 失败: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.trim();
            if detail.is_empty() {
                return Err(format!(
                    "plutil 转换 Info.plist 失败: {}",
                    output.status.code().unwrap_or(-1)
                ));
            }
            return Err(format!("plutil 转换 Info.plist 失败: {detail}"));
        }
        return Ok(String::from_utf8(output.stdout).ok());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Ok(None)
    }
}

pub fn extra_bin_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = home {
        dirs.push(home.join(".local").join("bin"));
    }
    dirs
}

pub fn explain_exec_error(program: &str, error: &std::io::Error) -> String {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("bad cpu")
        || lower.contains("exec format")
        || error.raw_os_error() == Some(86)
    {
        return format!(
            "{program} 的架构和这台 Mac 不一致（当前进程是 {}）：{text}",
            std::env::consts::ARCH
        );
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        return format!("没有找到 {program}");
    }
    format!("启动 {program} 失败：{text}")
}

/// `scutil --proxy` 的文本。环境变量里已经有代理时不要调用结果去覆盖。
pub fn proxy_from_scutil(text: &str) -> Option<String> {
    let http = proxy_endpoint(text, "HTTP");
    let https = proxy_endpoint(text, "HTTPS");
    let socks = proxy_endpoint(text, "SOCKS");
    socks.or(https).or(http)
}

fn proxy_endpoint(text: &str, name: &str) -> Option<String> {
    let enabled = scutil_value(text, &format!("{name}Enable"))?;
    if enabled == "0" {
        return None;
    }
    let host = scutil_value(text, &format!("{name}Proxy"))?;
    let port = scutil_value(text, &format!("{name}Port")).unwrap_or_else(|| "80".to_string());
    if host.is_empty() {
        return None;
    }
    let scheme = if name == "SOCKS" { "socks5h" } else { "http" };
    Some(format!("{scheme}://{host}:{port}"))
}

fn scutil_value(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((left, right)) = trimmed.split_once(':') else {
            continue;
        };
        if left.trim() == key {
            return Some(right.trim().to_string());
        }
    }
    None
}

/// 环境变量里已经有代理时返回 `None`，调用方不要覆盖。
pub fn proxy_assignments(env: &[(&str, &str)], scutil: &str) -> Option<String> {
    const KEYS: &[&str] = &[
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ];
    let already = env.iter().any(|(key, value)| {
        KEYS.iter().any(|name| key.eq_ignore_ascii_case(name)) && !value.trim().is_empty()
    });
    if already {
        return None;
    }
    proxy_from_scutil(scutil)
}

/// `en0`、`en1` 这一类。`utun`、`bridge`、`awdl`、`lo` 不算物理口。
pub fn macos_iface_is_physical(name: &str) -> bool {
    let Some(rest) = name.trim().strip_prefix("en") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
}

pub fn keychain_services(local_state: &str, app_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(local_state) {
        for pointer in ["/os_crypt/keychain_service", "/os_crypt/service_name"] {
            if let Some(name) = parsed.pointer(pointer).and_then(|value| value.as_str()) {
                push_unique(&mut out, name);
            }
        }
    }
    push_unique(&mut out, &format!("{app_name} Safe Storage"));
    out
}

fn push_unique(out: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if name.is_empty() || out.iter().any(|item| item == name) {
        return;
    }
    out.push(name.to_string());
}

/// `security find-generic-password` 的参数。密码走 stdout，不拼进 shell。
pub fn keychain_find_args(service: &str) -> Vec<String> {
    vec![
        "find-generic-password".to_string(),
        "-s".to_string(),
        service.to_string(),
        "-w".to_string(),
    ]
}

/// 钥匙串里的原文是 32 字节，或能解成 32 字节的 base64，才当作 v10 AES-GCM 的钥匙。
pub fn aes_key_from_keychain_secret(secret: &str) -> Result<Vec<u8>, String> {
    aes_key_from_keychain_bytes(secret.as_bytes())
}

pub fn aes_key_from_keychain_bytes(secret: &[u8]) -> Result<Vec<u8>, String> {
    let trimmed = strip_tool_newline(secret);
    if trimmed.is_empty() {
        return Err("钥匙串条目是空的".into());
    }
    if trimmed.len() == 32 {
        return Ok(trimmed.to_vec());
    }
    if let Ok(text) = std::str::from_utf8(trimmed) {
        if let Ok(decoded) =
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text)
        {
            if decoded.len() == 32 {
                return Ok(decoded);
            }
        }
    }
    Err("钥匙串里的钥匙长度不是 32 字节，没法按 v10 AES-GCM 解密".into())
}

/// `security -w` 在口令后面再写一个 `\n`。只去掉这一个，钥匙末尾的 `\r` 或空格留下。
fn strip_tool_newline(bytes: &[u8]) -> &[u8] {
    match bytes.split_last() {
        Some((&b'\n', rest)) => rest,
        _ => bytes,
    }
}

/// 非 Mac 的去重键仍是 ASCII 小写。Mac 再走比较键，把 `/private/tmp` 收成 `/tmp`。
pub fn dedupe_workspace_key(normalized: &str, macos: bool) -> String {
    let value = normalized.to_ascii_lowercase();
    if macos {
        mac_compare_key(&value)
    } else {
        value
    }
}

pub fn process_alive_from_kill(rc: i32, errno: Option<i32>) -> bool {
    rc == 0 || errno == Some(1)
}

pub struct MacCursorHit {
    pub exe: PathBuf,
    pub bundle: PathBuf,
    pub desktop: Option<PathBuf>,
    pub glass: Option<PathBuf>,
}

pub fn mac_cursor_hit(bundle: &Path, exists: impl Fn(&Path) -> bool) -> Option<MacCursorHit> {
    let exe = ["Grok Build", "Cursor"].iter()
        .map(|name| bundle.join("Contents").join("MacOS").join(name))
        .find(|exe| exists(exe))?;
    let mut desktop = None;
    let mut glass = None;
    for rel in [
        "Contents/Resources/app/out/vs/workbench",
        "Contents/Resources/app/out/vs/code/electron-sandbox/workbench",
    ] {
        let dir = bundle.join(rel);
        let desk = dir.join("workbench.desktop.main.js");
        let glass_js = dir.join("workbench.glass.main.js");
        if desktop.is_none() && exists(&desk) {
            desktop = Some(desk);
        }
        if glass.is_none() && exists(&glass_js) {
            glass = Some(glass_js);
        }
    }
    Some(MacCursorHit {
        exe,
        bundle: bundle.to_path_buf(),
        desktop,
        glass,
    })
}

/// 从 workbench 文件往上找到 `Something.app`。没有 `.app` 时不签名。
pub fn app_bundle_of(path: &Path) -> Option<PathBuf> {
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.extension().and_then(|ext| ext.to_str()) == Some("app") {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

/// Homebrew 的两个前缀，再加用户目录。调用方再按 PATH 找一遍。
pub fn pwsh_candidates(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = vec![
        PathBuf::from("/opt/homebrew/bin/pwsh"),
        PathBuf::from("/usr/local/bin/pwsh"),
    ];
    if let Some(home) = home {
        out.push(home.join(".local").join("bin").join("pwsh"));
    }
    out
}

pub struct WorkbenchMarks {
    pub iife: bool,
    pub hook: bool,
    pub calltool: bool,
    pub agentcap: bool,
    pub legacy_peer: bool,
    pub hook_anchor: Option<String>,
    pub ct_sites: usize,
}

pub fn workbench_marks(text: &str, version: &str) -> WorkbenchMarks {
    let iife_mark = format!("/*linger@{version}-iife-start*/");
    let hook_mark = format!("/*linger@{version}-hook-start*/");
    let ct_mark = format!("/*linger@{version}-calltool-start*/");
    let ct_fallback = format!("/*linger@{version}-calltool-fallback-start*/");
    let agent_mark = format!("/*linger@{version}-agentcap-start*/");
    let hook = text.contains(&hook_mark);
    WorkbenchMarks {
        iife: text.contains(&iife_mark),
        hook,
        calltool: text.contains(&ct_mark) || text.contains(&ct_fallback),
        agentcap: text.contains(&agent_mark),
        legacy_peer: text.contains(crate::legacy_compat::COMPOSER_STAMP),
        hook_anchor: hook.then(|| hook_anchor_name(text)).flatten(),
        ct_sites: text.matches(ct_mark.as_str()).count(),
    }
}

fn hook_anchor_name(text: &str) -> Option<String> {
    let marker = "/*linger-hook-anchor:";
    let at = text.find(marker)?;
    let rest = &text[at + marker.len()..];
    let end = rest.find("*/")?;
    let name = rest[..end].trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// Mac 上 Linger 自己拉起的子进程放进新进程组。Windows 这里什么都不做。
pub fn mark_owned_group(cmd: &mut std::process::Command) {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cmd;
    }
}

/// Mac 上按进程组收掉孙进程。Windows 仍只 `child.kill()`。
pub fn stop_owned_child(child: &mut std::process::Child) {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn killpg(pgrp: i32, sig: i32) -> i32;
        }
        let pid = child.id() as i32;
        if pid > 0 {
            killpg(pid, 15);
            killpg(pid, 9);
        }
    }
    let _ = child.kill();
}

#[cfg(target_os = "macos")]
pub fn read_platform_uuid() -> Option<String> {
    let output = std::process::Command::new("ioreg")
        .args(["-rd1", "-c", "IOPlatformExpertDevice"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    platform_uuid_from_ioreg(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
pub fn set_app_nap_blocked(busy: bool) {
    nap::set_busy(busy);
}

#[cfg(target_os = "macos")]
mod nap {
    use std::ffi::c_void;
    use std::sync::Mutex;

    #[link(name = "objc", kind = "dylib")]
    extern "C" {
        fn objc_getClass(name: *const i8) -> *mut c_void;
        fn sel_registerName(name: *const i8) -> *mut c_void;
        fn objc_msgSend();
    }

    static TOKEN: Mutex<usize> = Mutex::new(0);
    static LOGGED: Mutex<bool> = Mutex::new(false);

    pub fn set_busy(busy: bool) {
        let mut slot = match TOKEN.lock() {
            Ok(slot) => slot,
            Err(poison) => poison.into_inner(),
        };
        if busy {
            if *slot != 0 {
                return;
            }
            match with_pool(begin) {
                Some(token) => *slot = token as usize,
                None => log_once("beginActivity 没有返回活动令牌"),
            }
        } else if *slot != 0 {
            let token = *slot as *mut c_void;
            with_pool(|| end(token));
            *slot = 0;
        }
    }

    fn with_pool<T>(body: impl FnOnce() -> T) -> T {
        unsafe {
            let cls = objc_getClass(c"NSAutoreleasePool".as_ptr());
            let pool = if cls.is_null() {
                std::ptr::null_mut()
            } else {
                msg0(msg0(cls, c"alloc".as_ptr()), c"init".as_ptr())
            };
            let value = body();
            if !pool.is_null() {
                let _ = msg0(pool, c"drain".as_ptr());
            }
            value
        }
    }

    fn log_once(text: &str) {
        let mut logged = match LOGGED.lock() {
            Ok(logged) => logged,
            Err(poison) => poison.into_inner(),
        };
        if !*logged {
            *logged = true;
            eprintln!("[app-nap] {text}");
        }
    }

    fn msg0(recv: *mut c_void, sel: *const i8) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(recv, sel_registerName(sel)) }
    }

    fn begin() -> Option<*mut c_void> {
        unsafe {
            let cls = objc_getClass(c"NSProcessInfo".as_ptr());
            if cls.is_null() {
                return None;
            }
            let info = msg0(cls, c"processInfo".as_ptr());
            if info.is_null() {
                return None;
            }
            let reason = ns_string("Linger replies");
            if reason.is_null() {
                return None;
            }
            let f: extern "C" fn(*mut c_void, *mut c_void, u64, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let token = f(
                info,
                sel_registerName(c"beginActivityWithOptions:reason:".as_ptr()),
                0x00EF_FFFF,
                reason,
            );
            if token.is_null() {
                return None;
            }
            let retained = msg0(token, c"retain".as_ptr());
            if retained.is_null() {
                None
            } else {
                Some(retained)
            }
        }
    }

    fn end(token: *mut c_void) {
        unsafe {
            let cls = objc_getClass(c"NSProcessInfo".as_ptr());
            if cls.is_null() {
                return;
            }
            let info = msg0(cls, c"processInfo".as_ptr());
            if info.is_null() {
                return;
            }
            let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());
            f(info, sel_registerName(c"endActivity:".as_ptr()), token);
            let _ = msg0(token, c"release".as_ptr());
        }
    }

    fn ns_string(text: &str) -> *mut c_void {
        unsafe {
            let cls = objc_getClass(c"NSString".as_ptr());
            if cls.is_null() {
                return std::ptr::null_mut();
            }
            let obj = msg0(cls, c"alloc".as_ptr());
            if obj.is_null() {
                return std::ptr::null_mut();
            }
            let f: extern "C" fn(
                *mut c_void,
                *mut c_void,
                *const u8,
                usize,
                usize,
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
            f(
                obj,
                sel_registerName(c"initWithBytes:length:encoding:".as_ptr()),
                text.as_ptr(),
                text.len(),
                4,
            )
        }
    }
}

/// `kill(pid, 0)`：进程还在，或存在但没有发信号的权限，都算还在。不发真正的信号。
#[cfg(target_os = "macos")]
pub fn process_exists(pid: i64) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid <= 0 || pid > i32::MAX as i64 {
        return false;
    }
    let rc = unsafe { kill(pid as i32, 0) };
    process_alive_from_kill(rc, std::io::Error::last_os_error().raw_os_error())
}

pub fn platform_uuid_from_ioreg(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((left, right)) = trimmed.split_once('=') else {
            continue;
        };
        if !left.contains("IOPlatformUUID") {
            continue;
        }
        let uuid = right.trim().trim_matches('"').trim();
        if !uuid.is_empty() {
            return Some(uuid.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_label_keeps_windows_and_macos() {
        assert_eq!(os_label_of("windows"), "windows");
        assert_eq!(os_label_of("macos"), "macos");
        assert_eq!(os_label(), os_label_of(std::env::consts::OS));
        #[cfg(windows)]
        assert_eq!(os_label(), "windows");
    }

    #[test]
    fn mac_compare_folds_private_prefixes_case_and_nfd() {
        let composed = "/Users/A/caf\u{e9}";
        let decomposed = "/private/var/../Users/a/cafe\u{301}";
        assert_eq!(mac_compare_key("/private/tmp/Linger"), mac_compare_key("/tmp/linger"));
        assert_eq!(mac_compare_key("/PRIVATE/tmp/proj"), mac_compare_key("/tmp/proj"));
        assert_ne!(mac_compare_key("/private/tmpfoo"), mac_compare_key("/tmpfoo"));
        assert_eq!(mac_compare_key("/private/var/log"), mac_compare_key("/var/log"));
        assert_eq!(mac_compare_key(composed), mac_compare_key("/users/a/cafe\u{301}"));
        assert_ne!(mac_compare_key(decomposed), mac_compare_key(composed));
        assert!(mac_paths_equal("/Applications/ChatGPT.app/", "/applications/chatgpt.app"));
    }

    #[test]
    fn plist_executable_name_comes_from_the_string_after_the_key() {
        let xml = r#"<key>CFBundleExecutable</key>
        <string>ChatGPT</string>"#;
        assert_eq!(cf_bundle_executable(xml).as_deref(), Some("ChatGPT"));
        assert!(cf_bundle_executable("<key>CFBundleName</key><string>ChatGPT</string>").is_none());
        let binary = b"bplist00CFBundleExecutableChatGPT";
        assert!(matches!(classify_plist(binary), PlistLoad::Convert));
        match classify_plist(xml.as_bytes()) {
            PlistLoad::Xml(text) => {
                assert_eq!(cf_bundle_executable(&text).as_deref(), Some("ChatGPT"));
            }
            PlistLoad::Convert => panic!("xml plist should not be sent to plutil"),
        }
    }

    #[test]
    fn bundle_candidates_include_system_and_home() {
        let home = Path::new("/Users/a");
        let rows = macos_bundle_candidates(Some(home), "Grok Bot.app");
        assert_eq!(rows[0], PathBuf::from("/Applications/Grok Bot.app"));
        assert_eq!(rows[1], PathBuf::from("/Users/a/Applications/Grok Bot.app"));
    }

    #[test]
    fn ps_lines_match_only_that_bundle() {
        let text = "\
  12 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT
  13 /Applications/ChatGPT.app/Contents/Frameworks/ChatGPT Helper.app/Contents/MacOS/ChatGPT Helper
  44 /usr/bin/other
  9 /Users/a/Applications/Grok Bot.app/Contents/MacOS/Grok Bot
  15 /Applications/Other.app/Contents/MacOS/Other
";
        assert_eq!(pids_in_bundle(text, "ChatGPT.app"), vec![12, 13]);
        assert_eq!(pids_in_bundle(text, "Grok Bot.app"), vec![9]);
        assert!(pids_in_bundle(text, "Other.app") == vec![15]);
    }

    #[test]
    fn homebrew_dirs_list_both_prefixes() {
        let rows = extra_bin_dirs(Some(Path::new("/Users/a")));
        assert_eq!(rows[0], PathBuf::from("/opt/homebrew/bin"));
        assert_eq!(rows[1], PathBuf::from("/usr/local/bin"));
        assert_eq!(rows[2], PathBuf::from("/Users/a/.local/bin"));
        let pwsh = pwsh_candidates(Some(Path::new("/Users/a")));
        assert_eq!(pwsh[0], PathBuf::from("/opt/homebrew/bin/pwsh"));
        assert_eq!(pwsh[1], PathBuf::from("/usr/local/bin/pwsh"));
        assert_eq!(pwsh[2], PathBuf::from("/Users/a/.local/bin/pwsh"));
        let workbench = Path::new(
            "/Applications/Cursor.app/Contents/Resources/app/out/vs/workbench/workbench.desktop.main.js",
        );
        assert_eq!(
            app_bundle_of(workbench).as_deref(),
            Some(Path::new("/Applications/Cursor.app"))
        );
        assert!(app_bundle_of(Path::new("/tmp/workbench.desktop.main.js")).is_none());
    }

    #[test]
    fn find_app_reads_plist_and_rejects_translocation() {
        let root = std::env::temp_dir().join(format!(
            "linger-host-app-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let bundle = root.join("ChatGPT.app");
        let macos = bundle.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(
            bundle.join("Contents").join("Info.plist"),
            "<key>CFBundleExecutable</key><string>ChatGPT</string>",
        )
        .unwrap();
        let exe = macos.join("ChatGPT");
        std::fs::write(&exe, b"bin").unwrap();
        let found = find_macos_app_exe(&[bundle.clone()]).unwrap();
        assert_eq!(found, exe);
        let moved = root.join("AppTranslocation").join("ChatGPT.app");
        let moved_macos = moved.join("Contents").join("MacOS");
        std::fs::create_dir_all(&moved_macos).unwrap();
        std::fs::write(
            moved.join("Contents").join("Info.plist"),
            "<key>CFBundleExecutable</key><string>ChatGPT</string>",
        )
        .unwrap();
        std::fs::write(moved_macos.join("ChatGPT"), b"bin").unwrap();
        let err = find_macos_app_exe(&[moved]).unwrap_err();
        assert!(err.contains("应用程序"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scutil_and_ioreg_parsers() {
        let proxy = "\
HTTPEnable : 1
HTTPProxy : 127.0.0.1
HTTPPort : 8080
HTTPSEnable : 0
SOCKSEnable : 1
SOCKSProxy : 127.0.0.1
SOCKSPort : 1080
";
        assert_eq!(
            proxy_from_scutil(proxy).as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        let ioreg = r#""IOPlatformUUID" = "ABC-DEF""#;
        assert_eq!(platform_uuid_from_ioreg(ioreg).as_deref(), Some("ABC-DEF"));
    }

    #[test]
    fn exec_error_names_the_arch_mismatch() {
        let err = std::io::Error::new(std::io::ErrorKind::Other, "Bad CPU type in executable");
        let text = explain_exec_error("grok", &err);
        assert!(text.contains("x86_64") || text.contains("aarch64"));
        assert!(text.contains("grok"));
        let missing = std::io::Error::new(std::io::ErrorKind::NotFound, "No such file or directory");
        assert_eq!(explain_exec_error("grok", &missing), "没有找到 grok");
    }

    #[test]
    fn data_dirs_stay_on_appdata_unless_the_host_is_mac() {
        let appdata = Path::new(r"C:\Users\me\AppData\Roaming");
        let home = Path::new("/Users/me");
        assert_eq!(
            linger_data_dir(Some(appdata), Some(home), false).unwrap(),
            appdata.join("com.linger.app")
        );
        assert_eq!(
            linger_data_dir(Some(appdata), Some(home), true).unwrap(),
            home.join("Library")
                .join("Application Support")
                .join("com.linger.app")
        );
        assert!(linger_data_dir(None, Some(home), false).is_none());
        assert_eq!(
            cursor_storage_json_path(Some(appdata), Some(home), false).unwrap(),
            appdata
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("storage.json")
        );
        assert_eq!(
            cursor_storage_json_path(Some(appdata), Some(home), true).unwrap(),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("storage.json")
        );
    }

    #[test]
    fn proxy_assignment_does_not_override_an_existing_env() {
        let scutil = "SOCKSEnable : 1\nSOCKSProxy : 127.0.0.1\nSOCKSPort : 1080\n";
        assert_eq!(
            proxy_assignments(&[("HTTP_PROXY", "http://127.0.0.1:9")], scutil),
            None
        );
        assert_eq!(
            proxy_assignments(&[], scutil).as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
    }

    #[test]
    fn physical_iface_names_are_en_plus_digits() {
        assert!(macos_iface_is_physical("en0"));
        assert!(macos_iface_is_physical("en10"));
        assert!(!macos_iface_is_physical("en"));
        assert!(!macos_iface_is_physical("utun0"));
        assert!(!macos_iface_is_physical("bridge0"));
        assert!(!macos_iface_is_physical("lo0"));
    }

    #[test]
    fn keychain_service_order_and_aes_length() {
        let state = r#"{"os_crypt":{"keychain_service":"Custom Safe Storage"}}"#;
        let names = keychain_services(state, "Grok Bot");
        assert_eq!(names[0], "Custom Safe Storage");
        assert_eq!(names[1], "Grok Bot Safe Storage");
        assert_eq!(
            keychain_find_args("Grok Bot Safe Storage"),
            vec![
                "find-generic-password".to_string(),
                "-s".to_string(),
                "Grok Bot Safe Storage".to_string(),
                "-w".to_string(),
            ]
        );
        let key = "0123456789abcdef0123456789abcdef";
        assert_eq!(aes_key_from_keychain_secret(key).unwrap(), key.as_bytes());
        let mut with_newline = key.as_bytes().to_vec();
        with_newline.push(b'\n');
        assert_eq!(aes_key_from_keychain_bytes(&with_newline).unwrap(), key.as_bytes());
        let spaced = b"0123456789abcdef0123456789abcde ".to_vec();
        assert_eq!(spaced.len(), 32);
        let mut spaced_line = spaced.clone();
        spaced_line.push(b'\n');
        assert_eq!(aes_key_from_keychain_bytes(&spaced_line).unwrap(), spaced);
        let ends_cr = b"0123456789abcdef0123456789abcde\r".to_vec();
        assert_eq!(ends_cr.len(), 32);
        let mut ends_cr_line = ends_cr.clone();
        ends_cr_line.push(b'\n');
        assert_eq!(aes_key_from_keychain_bytes(&ends_cr_line).unwrap(), ends_cr);
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key.as_bytes());
        assert_ne!(encoded.len(), 32);
        assert_eq!(aes_key_from_keychain_bytes(encoded.as_bytes()).unwrap(), key.as_bytes());
        assert!(aes_key_from_keychain_secret("short").is_err());
        assert!(aes_key_from_keychain_bytes(b"\n").is_err());
        assert!(!process_alive_from_kill(-1, Some(3)));
        assert!(process_alive_from_kill(0, Some(3)));
        assert!(process_alive_from_kill(-1, Some(1)));
        assert_eq!(dedupe_workspace_key("/private/tmp/Proj", false), "/private/tmp/proj");
        assert_eq!(dedupe_workspace_key("/PRIVATE/tmp/Proj", true), "/tmp/proj");
    }

    #[test]
    fn cursor_bundle_hit_and_patch_marks() {
        let bundle = Path::new("/Applications/Cursor.app");
        let exe = bundle.join("Contents/MacOS/Cursor");
        let desktop = bundle.join("Contents/Resources/app/out/vs/workbench/workbench.desktop.main.js");
        let hit = mac_cursor_hit(bundle, |path| path == exe || path == desktop).unwrap();
        assert_eq!(hit.exe, exe);
        assert_eq!(hit.desktop.as_deref(), Some(desktop.as_path()));
        assert!(hit.glass.is_none());
        let text = "/*linger@0.3.3-iife-start*/ /*linger@0.3.3-hook-start*//*linger-hook-anchor:QuickAgent*/ /*linger@0.3.3-calltool-start*/ /*linger@0.3.3-agentcap-start*/";
        let marks = workbench_marks(text, "0.3.3");
        assert!(marks.iife && marks.hook && marks.calltool && marks.agentcap);
        assert_eq!(marks.hook_anchor.as_deref(), Some("QuickAgent"));
        assert_eq!(marks.ct_sites, 1);
        assert!(!workbench_marks(text, "0.0.1").iife);
    }
}
