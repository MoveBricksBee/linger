//! 平台信息、系统编码、外壳操作、更新下载与进程退出。
//!
//! 这一族原先全是返回 `null` 的空桩。契约取自反混淆前端（`.linger-reference/deob` 还原
//! `SettingsModal` / `BaseTooltip` 两个 chunk）：
//!
//! - `linger_get_platform()` -> **二元数组** `[os, arch]`，调用点是
//!   `let [os, arch] = await invoke(...)`，按 `os === "windows"` / `"macos"` 与
//!   `arch === "x86_64"` 选下载包。回对象的话解构出来就是 undefined。
//! - `linger_get_encoding_status()` -> `{ os, ansiCodePage, isLegacyAnsi }`。
//! - `linger_open_windows_region_settings()`、`linger_force_exit()` 无参无返回。
//! - `linger_show_in_folder({ path })`、`linger_open_installer({ path })`。
//! - `linger_download_update({ url, filename })` -> 落地路径字符串；过程中往
//!   `linger://update-progress` 发 `{downloaded, total, percent}`。
//! - `get_stable_machine_uid()` -> 字符串（聊天室拿它做 HMAC 身份）。
//!
//! 同族里 `linger_restart_app` / `save_image_from_url` / `lock_workspace` /
//! `get_close_eligibility` / `create_invite_code` 经全量扫描确认**前端从不调用**，
//! 所以留在 `mod.rs` 里当空桩，不在这里凭空造实现。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, UserAttentionType};
use tauri_plugin_opener::OpenerExt;

use super::no_window_command;
use super::Payload;

/// 前端 `listen("linger://update-progress", …)` 的事件名。
const UPDATE_PROGRESS_EVENT: &str = "linger://update-progress";
/// 安装包上限：避免错误链接或异常响应把磁盘写满。
const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
/// 进度事件节流：每累计这么多字节再发一次（末包与完成另发）。
const PROGRESS_EVERY_BYTES: u64 = 256 * 1024;

/// UTF-8 码页。系统 ANSI 码页不是它，Cursor 工具卡片里的中文就会显示成乱码。
const CODE_PAGE_UTF8: &str = "65001";

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "windows",
        // 前端按 `os === "macos"` 选 dmg，`std::env::consts::OS` 给的是 "macos"，一致。
        other => other,
    }
}

/// `[os, arch]`。前端是解构消费的，顺序不能换。
#[tauri::command(async)]
pub fn linger_get_platform(payload: Payload) -> Result<Value, String> {
    super::log_call("linger_get_platform", &payload);
    Ok(json!([os_name(), std::env::consts::ARCH]))
}

/// 从 `reg query` 的输出里取出某个值。
///
/// 输出形如 `    <名字>    <类型>    <值>`，缩进与分隔都是**多个**空格。值本身允许
/// 含空格（`REG_SZ` 存路径、显示名都很常见），所以只能定位到类型段之后整体切；
/// 按空白拆会把值截成第一个词，拆得不够彻底则会把类型名当成值。
#[cfg(windows)]
fn parse_reg_query(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let mut tokens = trimmed.split_whitespace();
        // 用整词相等而不是前缀：`ACP` 不能匹配到同一个键下的 `ACPFoo`。
        if tokens.next() != Some(name) {
            continue;
        }
        let kind = tokens.next()?;
        let offset = trimmed[name.len()..].find(kind)? + name.len() + kind.len();
        let value = trimmed[offset..].trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

#[cfg(windows)]
fn reg_value(key: &str, name: &str) -> Option<String> {
    let output = no_window_command("reg")
        .args(["query", key, "/v", name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_reg_query(&String::from_utf8_lossy(&output.stdout), name)
}

/// 系统 ANSI 码页。非 Windows 没有这个概念。
#[cfg(windows)]
fn ansi_code_page() -> Option<String> {
    reg_value(r"HKLM\SYSTEM\CurrentControlSet\Control\Nls\CodePage", "ACP")
}

#[cfg(not(windows))]
fn ansi_code_page() -> Option<String> {
    None
}

#[tauri::command(async)]
pub fn linger_get_encoding_status(payload: Payload) -> Result<Value, String> {
    super::log_call("linger_get_encoding_status", &payload);
    let code_page = ansi_code_page();
    // 读不到码页时按「不需要处理」报：宁可少提示一次，也不要在拿不准的机器上
    // 让用户去改系统区域设置。
    let legacy = code_page.as_deref().is_some_and(|cp| cp != CODE_PAGE_UTF8);
    Ok(json!({
        "os": os_name(),
        "ansiCodePage": code_page,
        "isLegacyAnsi": legacy,
    }))
}

/// 打开经典「控制面板 → 区域」的**管理**选项卡。
///
/// 「Beta：使用 Unicode UTF-8 提供全球语言支持」这个勾选项只在这里，新版设置应用
/// 没有——前端的操作指引也是这么写的，所以必须开 `intl.cpl` 而不是 ms-settings。
/// `,,2` 是选项卡下标（0 格式 / 1 位置 / 2 管理）。
#[tauri::command(async)]
pub fn linger_open_windows_region_settings(payload: Payload) -> Result<Value, String> {
    super::log_call("linger_open_windows_region_settings", &payload);
    #[cfg(windows)]
    {
        no_window_command("control")
            .args(["intl.cpl,,2"])
            .spawn()
            .map_err(|e| format!("打开区域设置失败: {e}"))?;
    }
    Ok(Value::Null)
}

/// 在文件管理器里定位到该文件。
///
/// Windows 用 `explorer /select,<path>`：它**成功时也返回非零退出码**，所以只能
/// spawn 完就不管，拿 status 判断会把正常情况报成失败。
#[tauri::command(async)]
pub fn linger_show_in_folder(app: AppHandle, path: String) -> Result<Value, String> {
    let target = std::path::PathBuf::from(&path);
    if !target.exists() {
        return Err(format!("路径不存在: {path}"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        no_window_command("explorer")
            // Explorer parses the raw command line: quote only the path, not
            // the entire /select,<path> argument, or spaces open the wrong folder.
            .raw_arg(format!("/select,\"{}\"", target.display()))
            .spawn()
            .map_err(|e| format!("打开资源管理器失败: {e}"))?;
        let _ = &app;
    }
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .args(["-R", "--"])
            .arg(&target)
            .status()
            .map_err(|e| format!("在访达中定位失败: {e}"))?;
        if !status.success() {
            return Err(format!(
                "在访达中定位失败: {}",
                status.code().unwrap_or(-1)
            ));
        }
        let _ = &app;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // 退而求其次：选不中文件，至少把它所在的目录打开。
        let dir = target.parent().unwrap_or(&target);
        app.opener()
            .open_path(dir.to_string_lossy().to_string(), None::<&str>)
            .map_err(|e| format!("打开目录失败: {e}"))?;
    }
    Ok(Value::Null)
}

/// 安装包扩展名白名单。下载落盘与打开安装器共用，避免改一边漏一边。
fn is_installer_ext(ext: &str) -> bool {
    matches!(
        ext,
        "exe" | "msi" | "dmg" | "pkg" | "appimage" | "deb"
    )
}

/// 只接受 https。不引 `url` crate：用前缀与主机段做最小校验即可挡住 file/http。
fn validate_update_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("下载地址为空".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("https://") {
        return Err("只允许 HTTPS 下载".into());
    }
    let rest = &trimmed["https://".len()..];
    if rest.is_empty() || rest.starts_with('/') {
        return Err("下载地址缺少主机名".into());
    }
    if rest.contains('@') {
        return Err("下载地址不能带用户名或密码".into());
    }
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("").trim();
    if host.is_empty() {
        return Err("下载地址缺少主机名".into());
    }
    // localhost 便于本地联调；其余主机名至少要有一个点。
    if host != "localhost" && !host.contains('.') {
        return Err("下载地址主机名无效".into());
    }
    Ok(())
}

/// 文件名只留 basename，且必须是安装包扩展名。路径分隔与 `..` 一律拒绝。
fn sanitize_update_filename(raw: &str) -> Result<String, String> {
    let name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches('.');
    if name.is_empty() || name == "." || name == ".." {
        return Err("安装包文件名无效".into());
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(format!("拒绝不安全的文件名: {raw}"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
    {
        return Err(format!("安装包文件名含非法字符: {name}"));
    }
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_installer_ext(&ext) {
        return Err(format!("拒绝非安装包文件名: {name}"));
    }
    Ok(name.to_string())
}

fn update_download_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let base = app
        .path()
        .download_dir()
        .or_else(|_| app.path().app_cache_dir())
        .map_err(|e| format!("无法定位下载目录: {e}"))?;
    let dir = base.join("linger-updates");
    fs::create_dir_all(&dir).map_err(|e| format!("创建下载目录失败: {e}"))?;
    Ok(dir)
}

fn update_http_client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .http1_only()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60 * 30))
        .user_agent(format!("Linger/{} (update)", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("创建下载客户端失败: {e}"))
}

fn emit_update_progress(app: &AppHandle, downloaded: u64, total: u64) {
    let percent = if total > 0 {
        (downloaded as f64 / total as f64) * 100.0
    } else {
        0.0
    };
    let _ = app.emit(
        UPDATE_PROGRESS_EVENT,
        json!({
            "downloaded": downloaded,
            "total": total,
            "percent": percent,
        }),
    );
}

/// 下载更新安装包：`{ url, filename }` -> 落地路径字符串。
///
/// 过程中往 `linger://update-progress` 推 `{downloaded, total, percent}`。前端设置页
/// 「下载并安装」听这个事件画进度，成功后再调 `linger_open_installer`。
#[tauri::command(async)]
pub fn linger_download_update(app: AppHandle, payload: Payload) -> Result<Value, String> {
    super::log_call("linger_download_update", &payload);
    let body = payload.as_ref().ok_or_else(|| "缺少下载参数".to_string())?;
    let url = body
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少 url".to_string())?;
    let filename = body
        .get("filename")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "缺少 filename".to_string())?;

    validate_update_url(url)?;
    let filename = sanitize_update_filename(filename)?;
    let dir = update_download_dir(&app)?;
    let dest = dir.join(&filename);
    let partial = dir.join(format!("{filename}.part"));

    if partial.exists() {
        let _ = fs::remove_file(&partial);
    }

    let client = update_http_client()?;
    let mut response = client
        .get(url.trim())
        .send()
        .map_err(|e| format!("下载请求失败: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("下载失败: HTTP {}", response.status()));
    }

    let total = response.content_length().unwrap_or(0);
    if total > MAX_UPDATE_BYTES {
        return Err(format!(
            "安装包过大（{total} 字节，上限 {MAX_UPDATE_BYTES}）"
        ));
    }

    let mut file =
        File::create(&partial).map_err(|e| format!("创建临时文件失败: {e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_emit: u64 = 0;
    emit_update_progress(&app, 0, total);

    loop {
        let n = response
            .read(&mut buf)
            .map_err(|e| format!("读取下载流失败: {e}"))?;
        if n == 0 {
            break;
        }
        let n_u = n as u64;
        if downloaded.saturating_add(n_u) > MAX_UPDATE_BYTES {
            let _ = fs::remove_file(&partial);
            return Err(format!(
                "安装包超过上限 {MAX_UPDATE_BYTES} 字节，已中止"
            ));
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入安装包失败: {e}"))?;
        downloaded += n_u;
        if downloaded - last_emit >= PROGRESS_EVERY_BYTES {
            emit_update_progress(&app, downloaded, total);
            last_emit = downloaded;
        }
    }
    file.flush()
        .map_err(|e| format!("落盘刷新失败: {e}"))?;
    drop(file);

    if downloaded == 0 {
        let _ = fs::remove_file(&partial);
        return Err("下载内容为空".into());
    }
    if total > 0 && downloaded != total {
        let _ = fs::remove_file(&partial);
        return Err(format!(
            "下载不完整: 已收 {downloaded} / 预期 {total} 字节"
        ));
    }

    if dest.exists() {
        fs::remove_file(&dest).map_err(|e| format!("覆盖旧安装包失败: {e}"))?;
    }
    fs::rename(&partial, &dest).map_err(|e| format!("完成落盘失败: {e}"))?;
    emit_update_progress(&app, downloaded, if total > 0 { total } else { downloaded });

    Ok(Value::String(dest.to_string_lossy().to_string()))
}

/// 用系统默认方式运行安装包。
///
/// 只放行安装包扩展名：这个路径来自更新流程下载下来的文件，一旦下载环节被换成任意
/// 路径，这里就是个「用桌面端的权限执行任意文件」的入口。
#[tauri::command(async)]
pub fn linger_open_installer(app: AppHandle, path: String) -> Result<Value, String> {
    let target = std::path::PathBuf::from(&path);
    if !target.is_file() {
        return Err(format!("安装包不存在: {path}"));
    }
    let ext = target
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_installer_ext(&ext) {
        return Err(format!("拒绝运行非安装包文件: {path}"));
    }
    app.opener()
        .open_path(target.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("启动安装包失败: {e}"))?;
    Ok(Value::Null)
}

/// 把主窗口叫到前面。右下角那张回复卡点下去时走这条。
///
/// 为什么不让前端自己调 Tauri 的 `setFocus()`：`capabilities/default.json` 只授了
/// `core:default`，里面不含 `core:window:allow-set-focus`，前端调用会被权限系统拒掉。
/// 而 Rust 侧本来就有这套 unminimize → show → set_focus 三连（第二个实例启动时的
/// `focusWindow` 帧走的就是它），复用即可，不抄第二份。
#[tauri::command(async)]
pub fn linger_focus_main_window(app: AppHandle, payload: Payload) -> Result<Value, String> {
    super::log_call("linger_focus_main_window", &payload);
    crate::bridge::focus_main_window(Some(&app));
    Ok(Value::Null)
}

/// 任务栏图标闪一下。
///
/// 窗口在后台时应用内的浮层用户根本看不见，这是把人叫回来的手段。系统通知那条路
/// 走不通：Tauri v2 通知插件的点击回调只在移动端，Windows 上弹出来了点它没有任何回调，
/// 而「点击跳转」正是这个功能的另一半。
///
/// 用 `Informational` 而不是 `Critical`：后者在 Windows 上会一直闪到窗口被激活为止，
/// 一条回复不值得这个强度。
#[tauri::command(async)]
pub fn linger_request_attention(app: AppHandle, payload: Payload) -> Result<Value, String> {
    super::log_call("linger_request_attention", &payload);
    let Some(window) = app.get_webview_window(crate::MAIN_WINDOW_LABEL) else {
        return Ok(Value::Null);
    };
    let _ = window.request_user_attention(Some(UserAttentionType::Informational));
    Ok(Value::Null)
}

/// 右下角回复弹框的页面（`frontend/reply-toast.html`）加载完了。此前到达的卡片这一刻画出来。
#[tauri::command(async)]
pub fn reply_toast_ready(app: AppHandle) -> Result<Value, String> {
    super::log_call("reply_toast_ready", &None);
    crate::reply_toast::mark_ready(&app);
    Ok(Value::Null)
}

/// 鼠标进出弹框。停着不消失，移开后至少再留一会儿。
#[tauri::command(async)]
pub fn reply_toast_hover(app: AppHandle, hovered: bool) -> Result<Value, String> {
    crate::reply_toast::set_hovered(&app, hovered);
    Ok(Value::Null)
}

/// 点了某张卡：切到那条会话，把主窗口叫到前面。
///
/// 不在这里推整库 `linger:state`。那一帧要把全部会话和全部消息再序列化一遍，主窗口
/// 解析完才切过去，回复完成弹框点进去就要空白等几秒。改为只发会话 id 和最后一条回复，
/// 主窗口用手里已有的消息立刻画出这一条。活动 id 已经落在库里，下一帧自然状态会跟上。
#[tauri::command(async)]
pub fn reply_toast_open(app: AppHandle, id: u64) -> Result<Value, String> {
    super::log_call("reply_toast_open", &Some(json!({ "id": id })));
    let Some(session_id) = crate::reply_toast::open(&app, id) else {
        return Ok(json!({ "opened": false }));
    };
    let store = app.state::<crate::store::Store>();
    store.op_set_active(Some(session_id.clone()))?;
    let last_message = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.messages.last())
            .map(|message| {
                json!({
                    "id": message.id,
                    "role": message.role,
                    "ts": message.ts,
                    "body": message.body,
                })
            })
    });
    let _ = app.emit(
        "linger:open-session",
        crate::reply_toast::open_session_event(&session_id, last_message),
    );
    crate::bridge::focus_main_window(Some(&app));
    Ok(json!({ "opened": true, "sessionId": session_id }))
}

/// 点了某张卡的 ×。
#[tauri::command(async)]
pub fn reply_toast_close(app: AppHandle, id: u64) -> Result<Value, String> {
    super::log_call("reply_toast_close", &Some(json!({ "id": id })));
    crate::reply_toast::close(&app, id);
    Ok(Value::Null)
}

/// 设置里的「试听」：按**未保存**的路径放一遍，放完才返回。
///
/// `path` 空/缺省 = 内置提示音。读不到、不是 WAV、系统拒播都以 `Err` 原样上抛——
/// 文案是给状态行直接显示的（见 `reply_sound::load_wav`）。这里**不**回落默认音：
/// 「回复到了」那条路回落是为了别静默，试听回落却会让用户以为选的文件能用。
///
/// 必须是 `#[tauri::command(async)]`：`SND_SYNC` 会阻塞到放完，主线程上就是整窗卡住。
#[tauri::command(async)]
pub fn play_reply_sound(path: Option<String>) -> Result<Value, String> {
    let path = path.unwrap_or_default();
    let path = path.trim();
    super::log_call("play_reply_sound", &Some(json!({ "path": path })));
    if path.is_empty() {
        crate::reply_sound::play_wav_blocking(crate::reply_sound::chime_wav())?;
        return Ok(json!({ "source": "default" }));
    }
    let bytes = crate::reply_sound::load_wav(std::path::Path::new(path))?;
    crate::reply_sound::play_wav_blocking(&bytes)?;
    Ok(json!({ "source": "file" }))
}

/// 立即退出。
///
/// 调用点是聊天室在「当前设备已被拉黑」时的收尾（`.catch(() => {})`），所以不能
/// 走优雅关闭窗口那一套——用户点不点关闭按钮都得走人。
#[tauri::command(async)]
pub fn linger_force_exit(app: AppHandle, payload: Payload) -> Result<Value, String> {
    super::log_call("linger_force_exit", &payload);
    app.exit(0);
    Ok(Value::Null)
}

/// 本机稳定标识。聊天室拿它做 HMAC 身份，所以**必须跨重启、跨升级不变**，
/// 且必须回字符串（调用点直接 `.trim()`）。
///
/// Windows 用 `MachineGuid`：装系统时生成，之后不再变，比网卡 MAC 稳（虚拟网卡、
/// USB 网卡插拔都会让 MAC 变）。读不到就退回「主机名 + 用户名」的哈希——同样稳定，
/// 只是不同机器同名时会撞，好过返回空串让上层拿不到身份。
#[tauri::command(async)]
pub fn get_stable_machine_uid(payload: Payload) -> Result<String, String> {
    super::log_call("get_stable_machine_uid", &payload);
    #[cfg(windows)]
    if let Some(guid) = reg_value(r"HKLM\SOFTWARE\Microsoft\Cryptography", "MachineGuid") {
        return Ok(guid);
    }
    #[cfg(target_os = "macos")]
    if let Some(uuid) = crate::host::read_platform_uuid() {
        return Ok(uuid);
    }
    Ok(fallback_machine_uid())
}

fn fallback_machine_uid() -> String {
    use std::hash::{Hash, Hasher};
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (host, user, std::env::consts::OS).hash(&mut hasher);
    format!("linger-{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 前端是 `let [os, arch] = await invoke(...)` 解构消费的：回对象的话两个变量
    /// 全是 undefined，更新流程会静默地选不到下载包。
    #[test]
    fn platform_is_a_two_element_tuple() {
        let v = linger_get_platform(Payload(None)).unwrap();
        let parts = v.as_array().expect("必须是数组");
        assert_eq!(parts.len(), 2, "契约是 [os, arch]: {v}");
        assert!(parts[0].as_str().is_some_and(|s| !s.is_empty()));
        assert!(parts[1].as_str().is_some_and(|s| !s.is_empty()));
        #[cfg(windows)]
        assert_eq!(parts[0], "windows");
    }

    #[test]
    fn encoding_status_has_the_three_consumed_fields() {
        let v = linger_get_encoding_status(Payload(None)).unwrap();
        assert!(v["os"].as_str().is_some());
        assert!(v["isLegacyAnsi"].is_boolean());
        assert!(v.get("ansiCodePage").is_some());
        #[cfg(windows)]
        {
            let cp = v["ansiCodePage"].as_str().expect("Windows 上应读得到 ACP");
            assert!(
                cp.chars().all(|c| c.is_ascii_digit()),
                "码页应是纯数字: {cp}"
            );
            assert_eq!(v["isLegacyAnsi"], cp != CODE_PAGE_UTF8);
        }
    }

    /// 分隔用的是多个空格，切得不对就会把 `REG_SZ` 这个**类型名**当成值返回，
    /// 而上层只会把它当成一个「不是 65001 的码页」照常用下去。
    #[cfg(windows)]
    #[test]
    fn reg_query_output_yields_the_value_not_the_type() {
        let acp = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Control\\Nls\\CodePage\r\n    ACP    REG_SZ    936\r\n\r\n";
        assert_eq!(parse_reg_query(acp, "ACP").as_deref(), Some("936"));

        // 值里带空格：不能被截成第一个词。
        let spaced = "    ProductName    REG_SZ    Windows 11 Pro\r\n";
        assert_eq!(
            parse_reg_query(spaced, "ProductName").as_deref(),
            Some("Windows 11 Pro")
        );

        // 名字要整词匹配，且查不到时回 None（上层据此走兜底）。
        let other = "    ACPFallback    REG_SZ    1252\r\n";
        assert_eq!(parse_reg_query(other, "ACP"), None);
        assert_eq!(parse_reg_query("", "ACP"), None);
    }

    /// 读不到就退回哈希兜底，但**不能返回空串**：上层直接拿它算 HMAC。
    #[test]
    fn machine_uid_is_non_empty_and_stable() {
        let a = get_stable_machine_uid(Payload(None)).unwrap();
        assert!(!a.trim().is_empty());
        assert_eq!(
            a,
            get_stable_machine_uid(Payload(None)).unwrap(),
            "同一台机器必须一致"
        );
        assert!(!fallback_machine_uid().trim().is_empty());
    }

    #[test]
    fn update_url_must_be_https_without_credentials() {
        assert!(validate_update_url("https://example.com/a.exe").is_ok());
        assert!(validate_update_url("http://example.com/a.exe").is_err());
        assert!(validate_update_url("file:///C:/a.exe").is_err());
        assert!(validate_update_url("https://user:pass@example.com/a.exe").is_err());
        assert!(validate_update_url("https:///a.exe").is_err());
        assert!(validate_update_url("").is_err());
    }

    #[test]
    fn update_filename_strips_dirs_and_rejects_non_installers() {
        assert_eq!(
            sanitize_update_filename("linger_0.3.2_x64-setup.exe").as_deref(),
            Ok("linger_0.3.2_x64-setup.exe")
        );
        // 只留 basename，路径穿越在 join 到下载目录前就被削掉。
        assert_eq!(
            sanitize_update_filename("../evil.exe").as_deref(),
            Ok("evil.exe")
        );
        assert_eq!(
            sanitize_update_filename(r"..\evil.msi").as_deref(),
            Ok("evil.msi")
        );
        assert_eq!(
            sanitize_update_filename("https://x/a/b/linger_update.dmg").as_deref(),
            Ok("linger_update.dmg")
        );
        assert!(sanitize_update_filename("notes.txt").is_err());
        assert!(sanitize_update_filename("").is_err());
        assert!(sanitize_update_filename("evil.exe.js").is_err());
        assert!(sanitize_update_filename("foo..bar.exe").is_err());
    }
}
