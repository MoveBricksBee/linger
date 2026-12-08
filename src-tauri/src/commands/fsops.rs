//! 文件面板的读写族命令。
//!
//! 入参键名逐字取自 `AppShell` 的直接 `invoke` 调用点（见反混淆产物
//! `_deob2/appshell_out`）：`read_file_content({path})`、
//! `write_file_content({path, content})`、`inspect_path({path})`、
//! `read_image_as_data_url({path, maxSizeBytes})`、`fs_watch_update_paths({paths})`、
//! `fs_watch_stop()`。目录变更走 `emit("linger:fs-changed", { dirs: [...] })`。
//!
//! 目录树本身在 `workspace::read_dir_tree`，节点形状与这里返回的保持一致，
//! 前端可以复用同一套渲染。

use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use super::workspace::normalize_path;

/// 文本读取上限。Monaco 拿到几十兆的单文件只会把渲染进程拖死，超限直接报错
/// 比让 UI 卡住更好。
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// 图片转 data URL 的缺省上限（前端会显式传 maxSizeBytes，这里只是兜底）。
const DEFAULT_MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const SEARCH_RESULT_LIMIT: usize = 200;
const SEARCH_VISIT_LIMIT: usize = 20_000;
const SEARCH_MAX_DEPTH: usize = 12;
/// 搜索与遍历时跳过的重目录：命中它们只会把 IPC 拖到几秒级。
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "target",
    "dist",
    "out",
    ".vite",
    ".next",
    "__pycache__",
    ".venv",
];
const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "svg", "avif",
];

fn is_image_ext(ext: &str) -> bool {
    IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

/// 起始目录：给不出存在的目录就让系统决定，别把对话框开在一个不存在的路径上。
fn dialog_start_dir(start_dir: Option<String>) -> Option<PathBuf> {
    start_dir.map(PathBuf::from).filter(|path| path.is_dir())
}

/// 选一个文件夹。取消返回 `null`。
///
/// 前端按 `await pickFolder({title, startDir}) ?? null` 消费（导出目录、转移恢复的固定
/// 输出目录都走它），拿到的必须是路径字符串本身，不是包着路径的对象。
///
/// **必须是 `#[tauri::command(async)]`**：`blocking_pick_folder` 会阻塞当前线程等用户点，
/// 放在主线程上就是整个窗口卡死。`async` 让 Tauri 把它丢到工作线程上跑。
#[tauri::command(async)]
pub fn pick_folder(
    app: AppHandle,
    title: Option<String>,
    start_dir: Option<String>,
) -> Result<Value, String> {
    let mut dialog = app.dialog().file();
    if let Some(title) = title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        dialog = dialog.set_title(title);
    }
    if let Some(dir) = dialog_start_dir(start_dir) {
        dialog = dialog.set_directory(dir);
    }
    Ok(match dialog.blocking_pick_folder() {
        Some(picked) => json!(file_path_string(picked)?),
        None => Value::Null,
    })
}

/// 选一个文件。取消返回 `null`。契约同 `pick_folder`。
#[tauri::command(async)]
pub fn pick_file(
    app: AppHandle,
    title: Option<String>,
    start_dir: Option<String>,
) -> Result<Value, String> {
    let mut dialog = app.dialog().file();
    if let Some(title) = title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        dialog = dialog.set_title(title);
    }
    if let Some(dir) = dialog_start_dir(start_dir) {
        dialog = dialog.set_directory(dir);
    }
    Ok(match dialog.blocking_pick_file() {
        Some(picked) => json!(file_path_string(picked)?),
        None => Value::Null,
    })
}

/// 给「回复提示音」挑一个 WAV。契约同 `pick_file`（路径字符串或 `null`），多两件事：
/// 只列 `*.wav`（`PlaySoundW` 只认它，列出 mp3 等于请用户去踩一个必错的坑）；
/// 起始目录落在系统自带的 `%SystemRoot%\Media`——本机现成几十个短音效，多数人要的就在里面。
#[tauri::command(async)]
pub fn pick_reply_sound_file(app: AppHandle) -> Result<Value, String> {
    let mut dialog = app
        .dialog()
        .file()
        .set_title("选择提示音（仅支持 .wav）")
        .add_filter("WAV 音频", &["wav"]);
    if let Some(dir) = windows_media_dir() {
        dialog = dialog.set_directory(dir);
    }
    Ok(match dialog.blocking_pick_file() {
        Some(picked) => json!(file_path_string(picked)?),
        None => Value::Null,
    })
}

/// `C:\Windows\Media`（按 `SystemRoot` 解析，不写死盘符）。不存在或不在 Windows 上就交给系统决定。
fn windows_media_dir() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")?;
    dialog_start_dir(Some(
        Path::new(&root)
            .join("Media")
            .to_string_lossy()
            .into_owned(),
    ))
}

fn file_path_string(picked: tauri_plugin_dialog::FilePath) -> Result<String, String> {
    picked
        .into_path()
        .map(|path| normalize_path(&path))
        .map_err(|e| format!("resolve picked path: {e}"))
}

/// 下载目录，仅用作上面两个对话框的起始目录；解析不出来时回 `null` 让系统决定。
#[tauri::command(async)]
pub fn get_download_dir(app: AppHandle) -> Result<Value, String> {
    Ok(match app.path().download_dir() {
        Ok(dir) => json!(normalize_path(&dir)),
        Err(e) => {
            eprintln!("[fsops] download dir unavailable: {e}");
            Value::Null
        }
    })
}

/// 用系统默认程序打开链接。
///
/// 前端拦截了聊天内容里的 `http(s)/mailto/tel` 链接交给它 —— 桌面 webview 里直接导航会把
/// 应用自己顶掉。只放行这几种协议：这里的 URL 来自模型输出的消息正文，等于不可信输入，
/// 放开 `file:` 之类等于给了任意本地执行的入口。
#[tauri::command(async)]
pub fn open_external(app: AppHandle, url: String) -> Result<Value, String> {
    let target = url.trim();
    if !is_openable_url(target) {
        return Err(format!("refusing to open unsupported url: {target}"));
    }
    app.opener()
        .open_url(target, None::<&str>)
        .map_err(|e| format!("open {target}: {e}"))?;
    Ok(Value::Null)
}

/// 只放行前端会拦截的那几种协议，且必须带上真正的目标（光一个 `https://` 不算）。
fn is_openable_url(url: &str) -> bool {
    ["http://", "https://", "mailto:", "tel:"]
        .iter()
        .any(|scheme| url.len() > scheme.len() && url[..scheme.len()].eq_ignore_ascii_case(scheme))
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    }
}

fn extension_of(path: &Path) -> String {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| normalize_path(path))
}

fn modified_ms(metadata: &fs::Metadata) -> Option<i64> {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

fn node_json(path: &Path, metadata: &fs::Metadata) -> Value {
    json!({
        "name": file_name_of(path),
        "path": normalize_path(path),
        "is_dir": metadata.is_dir(),
        "size": if metadata.is_file() { Some(metadata.len()) } else { None },
        "modified": modified_ms(metadata),
    })
}

// ---------------------------------------------------------------------------
// 读 / 写
// ---------------------------------------------------------------------------

/// 返回纯文本。前端至少有两个消费点：Monaco 显示，以及
/// `JSON.parse(await read_file_content(path))` 的批量指令导入——所以返回值必须是
/// 字符串，`null` 会让后者当场炸掉。
#[tauri::command(async)]
pub fn read_file_content(path: String) -> Result<String, String> {
    let target = PathBuf::from(&path);
    let metadata =
        fs::metadata(&target).map_err(|e| format!("stat {}: {e}", normalize_path(&target)))?;
    if metadata.is_dir() {
        return Err(format!("not a file: {}", normalize_path(&target)));
    }
    if metadata.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "file too large: {} ({} bytes, limit {MAX_TEXT_BYTES})",
            normalize_path(&target),
            metadata.len()
        ));
    }
    let bytes = fs::read(&target).map_err(|e| format!("read {}: {e}", normalize_path(&target)))?;
    // 非 UTF-8 用替换字符兜底：让编辑器能打开 GBK 之类的文件（可能有乱码），
    // 好过直接报错什么都不显示。
    Ok(decode_text_bytes(&bytes))
}

fn decode_text_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff,0xfe]) || bytes.starts_with(&[0xfe,0xff]) {
        let little=bytes[0]==0xff;
        let units: Vec<u16>=bytes[2..].chunks_exact(2).map(|pair|if little{u16::from_le_bytes([pair[0],pair[1]])}else{u16::from_be_bytes([pair[0],pair[1]])}).collect();
        let mut text=String::from_utf16_lossy(&units);if bytes.len()%2!=0{text.push('\u{fffd}');}return text;
    }
    String::from_utf8_lossy(bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(bytes)).into_owned()
}

fn looks_binary_bytes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xff,0xfe]) || bytes.starts_with(&[0xfe,0xff]) {return false;}
    bytes.contains(&0) || bytes.iter().filter(|byte|matches!(**byte,1..=8|11|14..=26|28..=31)).count()*16>bytes.len()
}

/// 返回 `true` 而不是 `null`：前端是否检查返回值无法从混淆代码里确认，
/// 而 `submit_reply` 已经演示过 `null` 被当作失败的后果。
#[tauri::command(async)]
pub fn write_file_content(path: String, content: String) -> Result<Value, String> {
    let target = PathBuf::from(&path);
    if target.is_dir() {
        return Err(format!("not a file: {}", normalize_path(&target)));
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(format!(
                "parent directory missing: {}",
                normalize_path(parent)
            ));
        }
    }
    fs::write(&target, content).map_err(|e| format!("write {}: {e}", normalize_path(&target)))?;
    Ok(Value::Bool(true))
}

/// 前端读 `.is_image` / `.name` / `.size` 三个字段（拖拽/粘贴路径时判断是不是图片）；
/// 其余字段按 read_dir_tree 的节点形状补齐。
#[tauri::command(async)]
pub fn inspect_path(path: String) -> Result<Value, String> {
    let target = PathBuf::from(&path);
    let ext = extension_of(&target);
    let Ok(metadata) = fs::metadata(&target) else {
        // 不存在不算错误：前端只是在探测一个路径，需要拿到 exists=false 的对象。
        return Ok(json!({
            "name": file_name_of(&target),
            "path": normalize_path(&target),
            "exists": false,
            "is_dir": false,
            "is_file": false,
            "is_image": false,
            "size": Value::Null,
            "modified": Value::Null,
            "ext": ext,
        }));
    };
    let is_file = metadata.is_file();
    let is_binary = is_file && fs::File::open(&target).ok().map(|file|{
        use std::io::Read;
        let mut bytes=Vec::new();let _=file.take(8192).read_to_end(&mut bytes);looks_binary_bytes(&bytes)
    }).unwrap_or(false);
    Ok(json!({
        "name": file_name_of(&target),
        "path": normalize_path(&target),
        "exists": true,
        "is_dir": metadata.is_dir(),
        "is_file": is_file,
        "is_image": is_file && is_image_ext(&ext),
        "is_binary": is_binary,
        "size": if is_file { Some(metadata.len()) } else { None },
        "modified": modified_ms(&metadata),
        "ext": ext,
    }))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 自带 base64 编码，避免为这一个命令引入依赖。
fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[(n >> 18 & 63) as usize] as char);
        out.push(B64[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[tauri::command(async)]
pub fn read_image_as_data_url(path: String, max_size_bytes: Option<u64>) -> Result<String, String> {
    let target = PathBuf::from(&path);
    let metadata =
        fs::metadata(&target).map_err(|e| format!("stat {}: {e}", normalize_path(&target)))?;
    if !metadata.is_file() {
        return Err(format!("not a file: {}", normalize_path(&target)));
    }
    let limit = max_size_bytes.unwrap_or(DEFAULT_MAX_IMAGE_BYTES);
    if limit > 0 && metadata.len() > limit {
        return Err(format!(
            "image too large: {} ({} bytes, limit {limit})",
            normalize_path(&target),
            metadata.len()
        ));
    }
    let bytes = fs::read(&target).map_err(|e| format!("read {}: {e}", normalize_path(&target)))?;
    Ok(format!(
        "data:{};base64,{}",
        mime_for_ext(&extension_of(&target)),
        base64_encode(&bytes)
    ))
}

// ---------------------------------------------------------------------------
// 按名搜索
// ---------------------------------------------------------------------------

/// 入参键名未能确认（唯一调用点在仍处于混淆状态的 `FileSearchModal`，且
/// webcrack 不在依赖里），所以关键词与根目录都接受几种常见拼法，谁到了用谁。
/// 全都缺失时返回空数组而不是报错——空列表比抛异常更符合搜索框的语义。
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub fn search_files_by_name(
    query: Option<String>,
    keyword: Option<String>,
    name: Option<String>,
    pattern: Option<String>,
    cwd: Option<String>,
    root: Option<String>,
    dir: Option<String>,
    path: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<Value>, String> {
    let needle = [query, keyword, name, pattern]
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty());
    let Some(needle) = needle else {
        return Ok(Vec::new());
    };
    let base = [cwd, root, dir, path]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .find(|p| p.is_dir())
        .or_else(|| super::workspace::active_workspace_path().map(PathBuf::from));
    let Some(base) = base.filter(|p| p.is_dir()) else {
        return Ok(Vec::new());
    };

    let needle = needle.to_lowercase();
    let cap = limit
        .unwrap_or(SEARCH_RESULT_LIMIT)
        .min(SEARCH_RESULT_LIMIT);
    let mut hits = Vec::new();
    let mut visited = 0usize;
    walk_search(&base, &needle, cap, 0, &mut visited, &mut hits);
    Ok(hits)
}

fn walk_search(
    dir: &Path,
    needle: &str,
    cap: usize,
    depth: usize,
    visited: &mut usize,
    hits: &mut Vec<Value>,
) {
    if hits.len() >= cap || depth > SEARCH_MAX_DEPTH || *visited >= SEARCH_VISIT_LIMIT {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if hits.len() >= cap || *visited >= SEARCH_VISIT_LIMIT {
            return;
        }
        *visited += 1;
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let path = entry.path();
        if metadata.is_dir() && !SKIP_DIRS.contains(&name.as_str()) {
            subdirs.push(path.clone());
        }
        if name.to_lowercase().contains(needle) {
            hits.push(node_json(&path, &metadata));
        }
    }
    // 广度优先感的遍历顺序：先把本层匹配完再下潜，浅层结果更可能是用户要的。
    for sub in subdirs {
        walk_search(&sub, needle, cap, depth + 1, visited, hits);
    }
}

// ---------------------------------------------------------------------------
// 目录监视
// ---------------------------------------------------------------------------

const FS_WATCH_INTERVAL: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct WatchState {
    paths: Vec<String>,
    fingerprints: HashMap<String, u64>,
}

static WATCH: Mutex<Option<WatchState>> = Mutex::new(None);
static WATCH_THREAD: OnceLock<()> = OnceLock::new();

/// 目录内容指纹：条目名 + 类型 + 大小 + mtime 的哈希。够用来判断「这个目录里有东西
/// 变了」，而这正是前端 `linger:fs-changed` 的处理粒度（它收到 dirs 后自己重新
/// read_dir_tree）。
fn dir_fingerprint(dir: &Path) -> u64 {
    let mut items: Vec<(String, bool, u64, i64)> = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            items.push((
                entry.file_name().to_string_lossy().to_string(),
                metadata.is_dir(),
                if metadata.is_file() {
                    metadata.len()
                } else {
                    0
                },
                modified_ms(&metadata).unwrap_or(0),
            ));
        }
    }
    items.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut hasher);
    hasher.finish()
}

/// 轮询式监视：只盯前端明确要求的那几个目录（工作区根 + 已展开的目录），
/// 所以每 1.5s 扫十几个目录的开销可以忽略。用轮询而不是 notify 是为了不引入依赖。
fn ensure_watch_thread(app: AppHandle) {
    if WATCH_THREAD.set(()).is_err() {
        return;
    }
    if let Err(error) = thread::Builder::new()
        .name("linger-fs-watch".into())
        .spawn(move || loop {
            thread::sleep(FS_WATCH_INTERVAL);
            let paths = WATCH
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|state| state.paths.clone()))
                .unwrap_or_default();
            if paths.is_empty() {
                continue;
            }
            let mut changed = Vec::new();
            for path in &paths {
                let fingerprint = dir_fingerprint(Path::new(path));
                let Ok(mut guard) = WATCH.lock() else {
                    continue;
                };
                let Some(state) = guard.as_mut() else {
                    continue;
                };
                match state.fingerprints.insert(path.clone(), fingerprint) {
                    // 首次见到只建立基线，不算变更，否则每次展开目录都会误报一次。
                    None => {}
                    Some(previous) if previous != fingerprint => changed.push(path.clone()),
                    Some(_) => {}
                }
            }
            if !changed.is_empty() {
                if let Err(error) = app.emit("linger:fs-changed", json!({ "dirs": changed })) {
                    eprintln!("[fs-watch] emit linger:fs-changed failed: {error}");
                }
            }
        })
    {
        eprintln!("[fs-watch] spawn watcher failed: {error}");
    }
}

fn set_watch_paths(app: AppHandle, paths: Vec<String>) {
    let normalized: Vec<String> = paths
        .into_iter()
        .map(|p| normalize_path(Path::new(&p)))
        .filter(|p| Path::new(p).is_dir())
        .collect();
    if let Ok(mut guard) = WATCH.lock() {
        let state = guard.get_or_insert_with(WatchState::default);
        // 丢掉已经不再监视的目录的指纹，避免长期占内存；留下的保持基线，
        // 这样重复调用 update_paths 不会把已知目录误报成变更。
        state.fingerprints.retain(|key, _| normalized.contains(key));
        state.paths = normalized;
    }
    ensure_watch_thread(app);
}

#[tauri::command(async)]
pub fn fs_watch_start(app: AppHandle, paths: Option<Vec<String>>) -> Result<Value, String> {
    set_watch_paths(app, paths.unwrap_or_default());
    Ok(Value::Bool(true))
}

#[tauri::command(async)]
pub fn fs_watch_update_paths(app: AppHandle, paths: Vec<String>) -> Result<Value, String> {
    set_watch_paths(app, paths);
    Ok(Value::Bool(true))
}

#[tauri::command(async)]
pub fn fs_watch_stop() -> Result<Value, String> {
    if let Ok(mut guard) = WATCH.lock() {
        if let Some(state) = guard.as_mut() {
            state.paths.clear();
            state.fingerprints.clear();
        }
    }
    Ok(Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `open_external` 的 URL 来自模型输出的消息正文——等于不可信输入。放开 `file:` /
    /// `javascript:` 之类等于给了任意本地执行的入口，所以白名单必须严格。
    #[test]
    fn open_external_only_accepts_web_and_contact_schemes() {
        for ok in [
            "https://example.com",
            "HTTP://example.com",
            "mailto:a@b.c",
            "tel:+8613800000000",
        ] {
            assert!(is_openable_url(ok), "应放行: {ok}");
        }
        for bad in [
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "vbscript:msgbox",
            "ms-msdt:/id",
            "https://",
            "",
            "example.com",
        ] {
            assert!(!is_openable_url(bad), "不该放行: {bad}");
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-fsops-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_write_roundtrip_and_directory_is_rejected() {
        let dir = temp_dir("rw");
        let file = dir.join("note.txt");

        assert_eq!(
            write_file_content(file.to_string_lossy().into(), "hello".into()).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            read_file_content(file.to_string_lossy().into()).unwrap(),
            "hello"
        );

        // 目录不能当文件读写
        assert!(read_file_content(dir.to_string_lossy().into()).is_err());
        assert!(write_file_content(dir.to_string_lossy().into(), "x".into()).is_err());
        // 父目录不存在时报错，而不是静默失败
        assert!(write_file_content(
            dir.join("missing").join("a.txt").to_string_lossy().into(),
            "x".into()
        )
        .is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn file_formats_detect_unknown_binary_and_decode_powershell_utf16() {
        let dir=temp_dir("format-encoding");
        let binary=dir.join("without_extension");fs::write(&binary,b"\0\x01binary data").unwrap();
        assert_eq!(inspect_path(binary.to_string_lossy().into_owned()).unwrap()["is_binary"],true);
        let text="$message = '🦅'\r\nWrite-Output $message";
        for little in [true,false] {
            let mut bytes=if little{vec![0xff,0xfe]}else{vec![0xfe,0xff]};
            for unit in text.encode_utf16(){bytes.extend(if little{unit.to_le_bytes()}else{unit.to_be_bytes()});}
            let script=dir.join(if little{"le.ps1"}else{"be.ps1"});fs::write(&script,&bytes).unwrap();
            assert_eq!(inspect_path(script.to_string_lossy().into_owned()).unwrap()["is_binary"],false);
            assert_eq!(read_file_content(script.to_string_lossy().into_owned()).unwrap(),text);
        }
        assert!(!looks_binary_bytes(b"text\n\t\x1b[32mcolor\x1b[0m"));
        let _=fs::remove_dir_all(dir);
    }

    #[test]
    fn read_file_content_survives_non_utf8() {
        let dir = temp_dir("gbk");
        let file = dir.join("gbk.txt");
        fs::write(&file, [0xC4, 0xE3, 0xBA, 0xC3]).unwrap();
        // 不能因为不是 UTF-8 就报错（GBK 文件要能打开，允许乱码）
        assert!(!read_file_content(file.to_string_lossy().into())
            .unwrap()
            .is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn inspect_path_reports_image_and_missing() {
        let dir = temp_dir("inspect");
        let png = dir.join("shot.PNG");
        fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();

        let v = inspect_path(png.to_string_lossy().into()).unwrap();
        assert_eq!(v["exists"], true);
        assert_eq!(v["is_file"], true);
        assert_eq!(v["is_image"], true);
        assert_eq!(v["name"], "shot.PNG");
        assert_eq!(v["size"], 8);

        let v = inspect_path(dir.to_string_lossy().into()).unwrap();
        assert_eq!(v["is_dir"], true);
        assert_eq!(v["is_image"], false);

        // 不存在的路径要给对象（前端直接读字段），不能报错
        let v = inspect_path(dir.join("nope.txt").to_string_lossy().into()).unwrap();
        assert_eq!(v["exists"], false);
        assert_eq!(v["is_image"], false);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFF, 0xFE, 0xFD]), "//79");
    }

    #[test]
    fn image_data_url_has_mime_and_respects_limit() {
        let dir = temp_dir("img");
        let png = dir.join("a.png");
        fs::write(&png, b"foobar").unwrap();

        let url = read_image_as_data_url(png.to_string_lossy().into(), None).unwrap();
        assert_eq!(url, "data:image/png;base64,Zm9vYmFy");
        assert!(read_image_as_data_url(png.to_string_lossy().into(), Some(3)).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn search_matches_by_substring_and_skips_heavy_dirs() {
        let dir = temp_dir("search");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("node_modules")).unwrap();
        fs::write(dir.join("src").join("Widget.vue"), "x").unwrap();
        fs::write(dir.join("readme.md"), "x").unwrap();
        fs::write(dir.join("node_modules").join("widget.js"), "x").unwrap();

        let hits = search_files_by_name(
            Some("widget".into()),
            None,
            None,
            None,
            Some(dir.to_string_lossy().into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let names: Vec<&str> = hits
            .iter()
            .map(|h| h["name"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(names, vec!["Widget.vue"], "node_modules 必须被跳过");

        // 关键词也接受 query 之外的拼法
        let hits = search_files_by_name(
            None,
            Some("readme".into()),
            None,
            None,
            None,
            Some(dir.to_string_lossy().into()),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(hits.len(), 1);

        // 没有关键词 -> 空数组，不报错
        assert!(search_files_by_name(
            None,
            None,
            None,
            None,
            Some(dir.to_string_lossy().into()),
            None,
            None,
            None,
            None
        )
        .unwrap()
        .is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn dir_fingerprint_tracks_content_changes() {
        let dir = temp_dir("fingerprint");
        let before = dir_fingerprint(&dir);
        fs::write(dir.join("new.txt"), "a").unwrap();
        let after = dir_fingerprint(&dir);
        assert_ne!(before, after, "新增文件必须改变指纹");

        fs::write(dir.join("new.txt"), "much longer content").unwrap();
        assert_ne!(after, dir_fingerprint(&dir), "内容变化必须改变指纹");

        let _ = fs::remove_dir_all(dir);
    }
}
