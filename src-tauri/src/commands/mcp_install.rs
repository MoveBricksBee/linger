use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::Payload;
use serde_json::{json, Map, Value};

const SERVER_NAME: &str = "linger";
const SCRIPT_NAME: &str = "linger_mcp_bridge.js";
const PORT_FILE_NAME: &str = "linger-bridge.port";
const SCRIPT_CONTENT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/mcp/linger_mcp_bridge.js"
));
fn write_bridge_atomic(path:&Path,content:&str)->Result<(),String>{
    if fs::read_to_string(path).ok().as_deref()==Some(content){return Ok(());}
    let temp=path.with_extension(format!("{}.tmp",crate::wait::decision::nonce()?));
    let result=(||{let mut f=fs::File::create(&temp).map_err(|e|e.to_string())?;f.write_all(content.as_bytes()).and_then(|_|f.sync_all()).map_err(|e|e.to_string())?;drop(f);fs::rename(&temp,path).map_err(|e|e.to_string())})();
    if result.is_err(){let _=fs::remove_file(&temp);}result
}

#[derive(Debug, Clone)]
struct McpPaths {
    cursor_dir: PathBuf,
    mcp_json: PathBuf,
    script_path: PathBuf,
    port_file: PathBuf,
}

impl McpPaths {
    fn from_cursor_dir(cursor_dir: PathBuf) -> Self {
        Self {
            mcp_json: cursor_dir.join("mcp.json"),
            script_path: cursor_dir.join(SCRIPT_NAME),
            port_file: cursor_dir.join(PORT_FILE_NAME),
            cursor_dir,
        }
    }

    fn default() -> Result<Self, String> {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .ok_or_else(|| "USERPROFILE/HOME not set; cannot locate Cursor config".to_string())?;
        Ok(Self::from_cursor_dir(home.join(".cursor")))
    }
}

#[tauri::command(async)]
pub fn install_mcp(payload: Payload) -> Result<Value, String> {
    super::log_call("install_mcp", &payload);
    if !install_allowed(payload.as_ref()) {
        let paths = McpPaths::default()?;
        return Ok(json!({
            "installed": is_installed_at(&paths),
            "skipped": true,
            "serverName": SERVER_NAME,
            "mcpPath": path_string(&paths.mcp_json),
            "scriptPath": path_string(&paths.script_path),
            "composerPatchInstalled": false,
            "composerPatchWarning": "LINGER_MCP_AUTOINSTALL 未启用；设置环境变量 LINGER_MCP_AUTOINSTALL=1 或在 install_mcp 传入 trigger:\"manual\" 后再安装。"
        }));
    }
    install_at(&McpPaths::default()?)
}

/// 「装没装」的短 TTL 记忆化缓存。
///
/// 判定本身只是读一次 mcp.json，单看不贵，贵在频率：标题栏那条巡检链挂在 window 的
/// focus 上，窗口在前台被交互时实测每秒来一次。前端已按 10 秒限流，这里同步一层，
/// 给设置弹窗以及以后可能新增的调用方兜底。TTL 与 auto_chat_hook 的 HOOK_STATUS_TTL
/// 一致，安装/卸载后由 invalidate_installed_cache 立即失效。
static INSTALLED_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
const INSTALLED_TTL: Duration = Duration::from_secs(10);

fn is_installed_cached() -> Result<bool, String> {
    if let Ok(guard) = INSTALLED_CACHE.lock() {
        if let Some((computed_at, installed)) = guard.as_ref() {
            if computed_at.elapsed() < INSTALLED_TTL {
                return Ok(*installed);
            }
        }
    }
    let installed = is_installed_at(&McpPaths::default()?);
    if let Ok(mut guard) = INSTALLED_CACHE.lock() {
        *guard = Some((Instant::now(), installed));
    }
    Ok(installed)
}

/// 装完/卸完之后丢弃缓存，让下一次查询立刻反映真实状态。
fn invalidate_installed_cache() {
    if let Ok(mut guard) = INSTALLED_CACHE.lock() {
        *guard = None;
    }
}

#[tauri::command(async)]
pub fn check_mcp_installed(payload: Payload) -> Result<Value, String> {
    super::log_call("check_mcp_installed", &payload);
    Ok(Value::Bool(is_installed_cached()?))
}

#[tauri::command(async)]
pub fn check_mcp_session_patch_installed(payload: Payload) -> Result<Value, String> {
    super::log_call("check_mcp_session_patch_installed", &payload);
    Ok(Value::Bool(
        false,
    ))
}

#[tauri::command(async)]
pub fn diagnose_mcp_bridge(payload: Payload) -> Result<Value, String> {
    super::log_call("diagnose_mcp_bridge", &payload);
    Ok(diagnose_at(&McpPaths::default()?))
}

#[tauri::command(async)]
pub fn diagnose_and_retry_mcp_bridge(payload: Payload) -> Result<Value, String> {
    super::log_call("diagnose_and_retry_mcp_bridge", &payload);
    diagnose_and_retry_at(&McpPaths::default()?)
}

#[tauri::command(async)]
pub fn uninstall_mcp_components(payload: Payload) -> Result<Value, String> {
    super::log_call("uninstall_mcp_components", &payload);
    uninstall_at(&McpPaths::default()?)
}

fn install_allowed(payload: Option<&Value>) -> bool {
    if payload
        .and_then(|v| v.get("trigger"))
        .and_then(Value::as_str)
        == Some("manual")
    {
        return true;
    }
    if payload
        .and_then(|v| v.get("confirm"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    std::env::var("LINGER_MCP_AUTOINSTALL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(true)
}

pub(crate) fn ensure_linger_entry() -> Result<Value, String> {
    install_at(&McpPaths::default()?)
}

fn install_at(paths: &McpPaths) -> Result<Value, String> {
    let mut config = read_mcp_config(&paths.mcp_json)?;
    {
        let servers = ensure_mcp_servers(&mut config)?;
        servers.insert(
            SERVER_NAME.into(),
            expected_server_config(&paths.script_path),
        );
    }

    fs::create_dir_all(&paths.cursor_dir)
        .map_err(|e| format!("mkdir {}: {e}", paths.cursor_dir.display()))?;
    write_bridge_atomic(&paths.script_path, SCRIPT_CONTENT)
        .map_err(|e| format!("write {}: {e}", paths.script_path.display()))?;
    write_mcp_config(&paths.mcp_json, &config)?;
    invalidate_installed_cache();

    let hook_installed = false;
    let composer_patch_warning = if hook_installed {
        Value::Null
    } else {
        json!("会话补丁未安装；请在标题栏或设置中安装「会话补丁」并重启 Cursor，否则 MCP wait 可能无法闭环。")
    };

    Ok(json!({
        "installed": true,
        "serverName": SERVER_NAME,
        "mcpPath": path_string(&paths.mcp_json),
        "scriptPath": path_string(&paths.script_path),
        "composerPatchInstalled": hook_installed,
        "decisionProtocolVersion":1,
        "requiresClientReconnect":true,
        "decisionUpgradeNote":"桥文件已更新；已运行的旧桥和宿主工具缓存需在当前请求结束后重新连接，重连前保留普通文字等待。",
        "composerPatchWarning": composer_patch_warning,
    }))
}

pub(crate) fn is_cursor_running() -> bool {
    #[cfg(windows)]
    {
        super::no_window_command("tasklist")
            .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains("Cursor.exe"))
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("pgrep")
            .args(["-x", "Cursor"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

fn uninstall_at(paths: &McpPaths) -> Result<Value, String> {
    let cursor_was_running = is_cursor_running();
    let mut removed_config = false;
    let mut has_legacy_peer_entry = false;
    if paths.mcp_json.exists() {
        let mut config = read_mcp_config(&paths.mcp_json)?;
        if let Some(servers) = config.get("mcpServers").and_then(Value::as_object) {
            has_legacy_peer_entry = servers.contains_key((crate::legacy_compat::PEER_NAME));
        }
        if let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) {
            removed_config = servers.remove(SERVER_NAME).is_some();
        }
        write_mcp_config(&paths.mcp_json, &config)?;
    }

    let mut removed_script = false;
    if paths.script_path.exists() {
        fs::remove_file(&paths.script_path)
            .map_err(|e| format!("remove {}: {e}", paths.script_path.display()))?;
        removed_script = true;
    }

    let mut removed_port_file = false;
    if paths.port_file.exists() && fs::remove_file(&paths.port_file).is_ok() {
        removed_port_file = true;
    }
    invalidate_installed_cache();

    // 走到这里就没有失败过：真删不掉的分支在上面已经 `?` 出去了。所以 ok 恒为真，
    // 「删掉了什么」交给 detail 说。旧写法把这两件事揉成一个布尔，结果只剩一个残留
    // 端口文件时会报 ok=false + 「未发现 linger MCP 组件」——既删了东西又说没找到。
    let uninstall_ok = true;
    let detail = if removed_config || removed_script || removed_port_file {
        "已移除 linger MCP 组件".to_string()
    } else {
        "未发现 linger MCP 组件".to_string()
    };

    Ok(json!({
        "ok": uninstall_ok,
        "installed": false,
        "cursorWasRunning": cursor_was_running,
        "cursorCloseOk": true,
        "cursorCloseError": Value::Null,
        "serverName": SERVER_NAME,
        "mcpPath": path_string(&paths.mcp_json),
        "scriptPath": path_string(&paths.script_path),
        "composerPatchInstalled": false,
        "uninstall": {
            "ok": uninstall_ok,
            "detail": detail,
            "bridgeFile": removed_script,
            "bridgePath": path_string(&paths.script_path),
            "removedMcpJson": removed_config,
            "mcpPath": path_string(&paths.mcp_json),
            "hasLegacyPeerEntry": has_legacy_peer_entry,
            "removedPortFile": removed_port_file,
            "portPath": path_string(&paths.port_file),
        },
        "removedConfig": removed_config,
        "removedScript": removed_script,
    }))
}

fn diagnose_step(name: &str, ok: bool, detail: impl Into<String>, error: Option<String>) -> Value {
    let mut step = json!({
        "name": name,
        "ok": ok,
        "detail": detail.into(),
    });
    if let Some(err) = error {
        step["error"] = json!(err);
    }
    step
}

fn diagnose_at(paths: &McpPaths) -> Value {
    let config_status = inspect_config(paths);
    let script_exists = paths.script_path.exists();
    let script_content = fs::read_to_string(&paths.script_path).ok();
    let script_empty = script_content
        .as_deref()
        .map(|content| content.trim().is_empty())
        .unwrap_or(false);
    let script_matches = script_content
        .as_deref()
        .map(script_matches_builtin)
        .unwrap_or(false);
    let port_text = fs::read_to_string(&paths.port_file)
        .ok()
        .map(|value| value.trim().to_string());
    let bridge_port = port_text
        .as_deref()
        .and_then(|value| value.parse::<u16>().ok());
    let bridge_reachable = bridge_port
        .map(|port| {
            TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(200),
            )
            .is_ok()
        })
        .unwrap_or(false);

    let mcp_json_ok = paths.mcp_json.exists() && config_status.error.is_none();
    let linger_entry_ok = config_status.linger_entry_matches;
    let script_ok = script_exists && script_matches;
    let port_ok = paths.port_file.exists() && bridge_port.is_some();
    let bridge_ok = bridge_reachable;
    let (stdio_ok, stdio_detail, stdio_error) = probe_mcp_stdio(&paths.script_path);
    let disk_ok = linger_entry_ok && script_ok;

    let script_error = if !script_exists {
        Some("脚本不存在".into())
    } else if script_empty {
        Some("脚本为空".into())
    } else if !script_matches {
        Some("脚本内容与内置版本不一致".into())
    } else {
        None
    };

    let mut steps = vec![
        diagnose_step(
            "mcp.json 可读",
            mcp_json_ok,
            if paths.mcp_json.exists() {
                path_string(&paths.mcp_json)
            } else {
                "mcp.json 不存在（安装时会创建）".into()
            },
            config_status.error.clone(),
        ),
        diagnose_step(
            "linger 条目匹配",
            linger_entry_ok,
            if config_status.linger_entry_present {
                "mcpServers.linger 已存在".to_string()
            } else {
                "mcpServers.linger 缺失".to_string()
            },
            None,
        ),
        diagnose_step(
            "linger 脚本落盘",
            script_ok,
            path_string(&paths.script_path),
            script_error,
        ),
        diagnose_step("端口文件", port_ok, path_string(&paths.port_file), None),
        diagnose_step(
            "bridge 可达",
            bridge_ok,
            bridge_port
                .map(|p| format!("127.0.0.1:{p}"))
                .unwrap_or_else(|| "端口文件缺失或无效".into()),
            None,
        ),
        diagnose_step("MCP stdio", stdio_ok, stdio_detail, stdio_error),
    ];

    if !config_status.peer_wait_servers.is_empty() {
        steps.push(diagnose_step(
            "同功能 wait MCP",
            false,
            format!(
                "检测到 {}（点标题栏规则可让 linger 独占）",
                config_status.peer_wait_servers.join("、")
            ),
            Some("这些条目与 linger 抢 wait 循环，不会被 install_mcp 自动删除".into()),
        ));
    }

    let ok = disk_ok && stdio_ok;
    let hook_installed = false;

    json!({
        "ok": ok,
        "steps": steps,
        "installed": linger_entry_ok && script_matches,
        "diskOk": disk_ok,
        "stdioOk": stdio_ok,
        "scriptEmpty": script_empty,
        "serverName": SERVER_NAME,
        "mcpPath": path_string(&paths.mcp_json),
        "scriptPath": path_string(&paths.script_path),
        "portPath": path_string(&paths.port_file),
        "mcpJsonExists": paths.mcp_json.exists(),
        "mcpJsonError": config_status.error,
        "lingerEntryPresent": config_status.linger_entry_present,
        "lingerEntryMatches": config_status.linger_entry_matches,
        "legacyPeerEntryPresent": config_status.legacy_peer_entry_present,
        "peerWaitServers": config_status.peer_wait_servers,
        "scriptExists": script_exists,
        "scriptMatches": script_matches,
        "bridgePortFileExists": paths.port_file.exists(),
        "bridgePort": bridge_port,
        "bridgeReachable": bridge_reachable,
        "composerPatchInstalled": hook_installed,
    })
}

fn diagnose_and_retry_at(paths: &McpPaths) -> Result<Value, String> {
    let before = diagnose_at(paths);
    let disk_ok = before
        .get("diskOk")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let repaired = if !disk_ok {
        install_at(paths)?;
        true
    } else {
        false
    };
    Ok(json!({
        "diagnosis": diagnose_at(paths),
        "repaired": repaired,
    }))
}

fn script_matches_builtin(content: &str) -> bool {
    !content.trim().is_empty() && content == SCRIPT_CONTENT
}

fn is_installed_at(paths: &McpPaths) -> bool {
    let status = inspect_config(paths);
    status.linger_entry_matches
        && fs::read_to_string(&paths.script_path)
            .map(|content| script_matches_builtin(&content))
            .unwrap_or(false)
}

// Cold Node startup can exceed 3s while several clients are compiling or
// scanning files. Keep the real protocol check, with enough startup headroom.
const STDIO_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

fn probe_mcp_stdio(script_path: &Path) -> (bool, String, Option<String>) {
    let detail = path_string(script_path);
    if !script_path.exists() {
        return (false, detail, Some("脚本不存在".into()));
    }
    match fs::read_to_string(script_path) {
        Ok(content) if content.trim().is_empty() => {
            return (false, detail, Some("脚本为空".into()));
        }
        Ok(_) => {}
        Err(e) => return (false, detail, Some(format!("读脚本失败: {e}"))),
    }

    let isolate_dir = std::env::temp_dir().join(format!(
        "linger-mcp-probe-{}-{}",
        std::process::id(),
        crate::store::now_ms()
    ));
    if let Err(e) = fs::create_dir_all(&isolate_dir) {
        return (false, detail, Some(format!("创建探针目录失败: {e}")));
    }
    let isolate_port = isolate_dir.join("linger-bridge.port");
    if let Err(e) = fs::write(&isolate_port, "1") {
        let _ = fs::remove_dir_all(&isolate_dir);
        return (false, detail, Some(format!("写探针端口文件失败: {e}")));
    }

    // 必须走 no_window_command：桌面是 GUI 进程，直接 spawn 控制台程序会在用户屏幕上
    // 弹一个终端窗口（默认终端是 Windows Terminal 时就是它在闪），每 10s 探针一次就闪一次。
    let mut child = match super::no_window_command("node")
        .arg(script_path)
        .current_dir(&isolate_dir)
        .env("LINGER_BRIDGE_PORT_FILE", &isolate_port)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            let _ = fs::remove_dir_all(&isolate_dir);
            return (false, "node".into(), Some(format!("无法启动 node: {e}")));
        }
    };

    let finish = |ok: bool,
                  detail: String,
                  error: Option<String>,
                  child: &mut std::process::Child,
                  isolate_dir: &Path| {
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(isolate_dir);
        (ok, detail, error)
    };

    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            return finish(
                false,
                detail,
                Some("node stdin 不可用".into()),
                &mut child,
                &isolate_dir,
            );
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            return finish(
                false,
                detail,
                Some("node stdout 不可用".into()),
                &mut child,
                &isolate_dir,
            );
        }
    };

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "linger-diagnose", "version": "0" }
        }
    });
    let list = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    if let Err(e) = writeln!(stdin, "{init}")
        .and_then(|_| writeln!(stdin, "{list}"))
        .and_then(|_| stdin.flush())
    {
        return finish(
            false,
            detail,
            Some(format!("写 stdin 失败: {e}")),
            &mut child,
            &isolate_dir,
        );
    }
    // A live MCP client keeps stdin open until its responses have arrived.
    // EOF can terminate the server before an asynchronous tools/list completes.
    let _stdin = stdin;

    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let deadline = Instant::now() + STDIO_PROBE_TIMEOUT;
    let mut saw_wait = false;
    let mut last_error = None;
    while Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remain.min(Duration::from_millis(200))) {
            Ok(line) => {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if value.get("id") == Some(&json!(2)) {
                    let has_wait = value
                        .pointer("/result/tools")
                        .and_then(Value::as_array)
                        .map(|tools| {
                            tools.iter().any(|tool| {
                                tool.get("name").and_then(Value::as_str)
                                    == Some("wait_for_user_input") && tool.pointer("/inputSchema/properties/decision").is_some_and(Value::is_object)
                            })
                        })
                        .unwrap_or(false);
                    if has_wait {
                        saw_wait = true;
                    } else {
                        last_error = Some("tools/list 缺少结构化 decision schema；请更新桥文件并重新连接宿主 MCP".into());
                    }
                    break;
                }
                if let Some(error) = value.get("error") {
                    last_error = Some(error.to_string());
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if child.try_wait().ok().flatten().is_some() {
                    last_error = Some("node 已退出，未完成 tools/list".into());
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                last_error = Some("node 秒退或 stdout 关闭".into());
                break;
            }
        }
    }

    if saw_wait {
        finish(
            true,
            "initialize + tools/list 含 wait_for_user_input".into(),
            None,
            &mut child,
            &isolate_dir,
        )
    } else {
        finish(
            false,
            detail,
            Some(last_error.unwrap_or_else(|| format!("stdio 探针超时（{}s）", STDIO_PROBE_TIMEOUT.as_secs()))),
            &mut child,
            &isolate_dir,
        )
    }
}

#[derive(Debug, Default)]
struct ConfigStatus {
    error: Option<String>,
    linger_entry_present: bool,
    linger_entry_matches: bool,
    legacy_peer_entry_present: bool,
    peer_wait_servers: Vec<String>,
}

fn inspect_config(paths: &McpPaths) -> ConfigStatus {
    let mut status = ConfigStatus::default();
    let config = match read_mcp_config(&paths.mcp_json) {
        Ok(config) => config,
        Err(e) => {
            status.error = Some(e);
            return status;
        }
    };
    let Some(servers) = config.get("mcpServers").and_then(Value::as_object) else {
        return status;
    };
    status.legacy_peer_entry_present = servers.contains_key((crate::legacy_compat::PEER_NAME));
    status.peer_wait_servers = super::mcp_peers::list_peer_wait_servers(servers);
    status.linger_entry_present = servers.contains_key(SERVER_NAME);
    status.linger_entry_matches = servers
        .get(SERVER_NAME)
        .map(|entry| entry == &expected_server_config(&paths.script_path))
        .unwrap_or(false);
    status
}

fn read_mcp_config(path: &Path) -> Result<Value, String> {
    if !path.exists() {
        return Ok(json!({ "mcpServers": {} }));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let value: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
    if !value.is_object() {
        return Err(format!("{} root must be a JSON object", path.display()));
    }
    Ok(value)
}

fn write_mcp_config(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut body = serde_json::to_string_pretty(value)
        .map_err(|e| format!("serialize {}: {e}", path.display()))?;
    body.push('\n');
    write_bridge_atomic(path, &body).map_err(|e| format!("write {}: {e}", path.display()))
}

fn ensure_mcp_servers(value: &mut Value) -> Result<&mut Map<String, Value>, String> {
    let root = value
        .as_object_mut()
        .ok_or_else(|| "mcp config root must be a JSON object".to_string())?;
    root.entry("mcpServers").or_insert_with(|| json!({}));
    root.get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "mcpServers must be a JSON object".to_string())
}

fn expected_server_config(script_path: &Path) -> Value {
    json!({
        "command": "node",
        "args": [path_string(script_path)],
    })
}

fn external_server_config(script_path: &Path, engine: &str) -> Value {
    json!({
        "command": "node",
        "args": [path_string(script_path)],
        "env": { "LINGER_CLIENT_ENGINE": engine },
    })
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

/// 把桥接脚本写到应用目录，并在 Claude / Codex 的用户配置里补 linger。
/// 不改 Cursor 的 `mcp.json`。
pub(crate) fn ensure_external_client_mcp() -> Result<(), String> {
    let script = external_bridge_script()?;
    if let Err(error)=ensure_claude_decision_hook(&script){eprintln!("[mcp] native Claude decision hook not installed: {error}");}
    if let Err(error) = ensure_claude_mcp(&script) {
        eprintln!("[mcp] claude entry skipped: {error}");
    }
    if let Err(error) = ensure_codex_mcp(&script) {
        eprintln!("[mcp] codex entry skipped: {error}");
    }
    if let Err(error) = ensure_antigravity_mcp(&script) {
        eprintln!("[mcp] antigravity entry skipped: {error}");
    }
    Ok(())
}

fn ensure_claude_decision_hook(script:&Path)->Result<(),String>{
    let home=std::env::var_os("USERPROFILE").or_else(||std::env::var_os("HOME")).ok_or("No home directory")?;
    let hook=script.with_file_name("linger_claude_decision_hook.cjs");
    write_bridge_atomic(&hook,include_str!("../../resources/mcp/linger_claude_decision_hook.cjs"))?;
    ensure_claude_decision_hook_at(&PathBuf::from(home).join(".claude/settings.json"),&hook)
}
fn ensure_claude_decision_hook_at(settings:&Path,hook:&Path)->Result<(),String>{
    use base64::Engine;
    let mut value=if settings.exists(){serde_json::from_slice::<Value>(&fs::read(settings).map_err(|e|e.to_string())?).map_err(|e|e.to_string())?}else{json!({})};
    let object=value.as_object_mut().ok_or("Claude settings must be an object")?;
    let hooks=object.entry("hooks").or_insert_with(||json!({})).as_object_mut().ok_or("Claude hooks must be an object")?;
    let encoded=base64::engine::general_purpose::STANDARD.encode(hook.to_string_lossy().as_bytes());
    let command=format!("node -e \"/*linger-native-decisions-v1*/require(Buffer.from('{encoded}','base64').toString('utf8')).runStdin()\"");
    for(event,matcher) in [("PermissionRequest","*"),("PreToolUse","AskUserQuestion")]{
        let entries=hooks.entry(event).or_insert_with(||json!([])).as_array_mut().ok_or("Claude hook event must be an array")?;
        for entry in entries.iter_mut(){if let Some(list)=entry.get_mut("hooks").and_then(Value::as_array_mut){list.retain(|h|!h["command"].as_str().is_some_and(|c|c.contains("/*linger-native-decisions-v1*/")));}}
        entries.retain(|e|!e["hooks"].as_array().is_some_and(Vec::is_empty));
        entries.push(json!({"matcher":matcher,"hooks":[{"type":"command","command":command,"timeout":3600}]}));
    }
    if let Some(parent)=settings.parent(){fs::create_dir_all(parent).map_err(|e|e.to_string())?;}
    write_mcp_config(settings,&value)
}

fn external_bridge_script() -> Result<PathBuf, String> {
    let macos = cfg!(target_os = "macos");
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let root = crate::host::linger_data_dir(appdata.as_deref(), home.as_deref(), macos)
        .ok_or_else(|| {
            if macos {
                "HOME 未设置".to_string()
            } else {
                "APPDATA 未设置".to_string()
            }
        })?;
    let path = root.join(SCRIPT_NAME);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    if fs::read_to_string(&path).ok().as_deref() != Some(SCRIPT_CONTENT) {
        write_bridge_atomic(&path, SCRIPT_CONTENT).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(path)
}

fn ensure_claude_mcp(script: &Path) -> Result<(), String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or_else(|| "USERPROFILE/HOME not set".to_string())?;
    let path = PathBuf::from(home).join(".claude.json");
    let mut value = if path.is_file() {
        let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        serde_json::from_str::<Value>(&text).map_err(|e| format!("parse {}: {e}", path.display()))?
    } else {
        json!({})
    };
    if !value.is_object() {
        return Err(format!("{} 不是 JSON 对象", path.display()));
    }
    let changed = {
        let servers = ensure_mcp_servers(&mut value)?;
        match servers.get(SERVER_NAME) {
            None => {
                servers.insert(SERVER_NAME.into(), external_server_config(script, "claude"));
                true
            }
            Some(entry) => {
                entry
                    .get("env")
                    .and_then(|env| env.get("LINGER_CLIENT_ENGINE"))
                    .and_then(Value::as_str)
                    != Some("claude")
            }
        }
    };
    if !changed {
        return Ok(());
    }
    if let Some(servers) = value.get_mut("mcpServers").and_then(Value::as_object_mut) {
        if let Some(entry) = servers.get_mut(SERVER_NAME).and_then(Value::as_object_mut) {
            let env = entry.entry("env").or_insert_with(|| json!({}));
            if let Some(env) = env.as_object_mut() {
                env.insert("LINGER_CLIENT_ENGINE".into(), json!("claude"));
            }
        }
    }
    write_mcp_config(&path, &value)
}

/// Linger 写的 kiro-cli agent 都带这个描述前缀。没有它的同名文件是用户自己的，不覆盖。
const KIRO_AGENT_MARK: &str = "Managed by Linger";
/// 终端里用：`kiro-cli chat --agent linger`。带 linger MCP 和等待指令。
pub(crate) const KIRO_TERMINAL_AGENT: &str = "linger";

/// 写 `~/.kiro/agents/linger.json`（终端）和 `linger-acp.json`（Linger 拉起的 ACP 进程）。
///
/// 只动这两个文件。不写 `~/.kiro/settings/mcp.json`，也不写 `~/.kiro/steering`：
/// Kiro IDE 也读那两处，写进去会把 IDE 的会话算成 kiro-cli。用户默认 agent 不改。
pub(crate) fn ensure_kiro_agents() -> Result<(), String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or_else(|| "USERPROFILE/HOME not set".to_string())?;
    let dir = PathBuf::from(home).join(".kiro").join("agents");
    let script = external_bridge_script()?;
    ensure_kiro_agents_at(&dir, &script, &super::workspace::kiro_linger_rules()).map(|_| ())
}

/// 返回实际改写了的文件名。
pub(crate) fn ensure_kiro_agents_at(
    dir: &Path,
    script: &Path,
    prompt: &str,
) -> Result<Vec<String>, String> {
    let terminal = json!({
        "name": KIRO_TERMINAL_AGENT,
        "description": format!("{KIRO_AGENT_MARK}: kiro-cli with the Linger wait host. Run `kiro-cli chat --agent {KIRO_TERMINAL_AGENT}`."),
        "prompt": prompt,
        "mcpServers": {
            SERVER_NAME: external_server_config(script, crate::platforms::KIRO_PLATFORM),
        },
        "tools": ["*"],
        "allowedTools": [format!("@{SERVER_NAME}/wait_for_user_input")],
        "includeMcpJson": true,
    });
    let acp = json!({
        "name": crate::platforms::acp_cli::KIRO_ACP_AGENT,
        "description": format!("{KIRO_AGENT_MARK}: agent for kiro-cli sessions started by Linger. The linger MCP server is attached per session."),
        "prompt": prompt,
        "tools": ["*"],
        "allowedTools": [format!("@{SERVER_NAME}/wait_for_user_input")],
        "includeMcpJson": true,
    });
    let mut written = Vec::new();
    for (name, body) in [
        (KIRO_TERMINAL_AGENT, terminal),
        (crate::platforms::acp_cli::KIRO_ACP_AGENT, acp),
    ] {
        let path = dir.join(format!("{name}.json"));
        if path.is_file() {
            let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            let current = serde_json::from_str::<Value>(&text).ok();
            let ours = current
                .as_ref()
                .and_then(|value| value.get("description"))
                .and_then(Value::as_str)
                .is_some_and(|text| text.starts_with(KIRO_AGENT_MARK));
            if !ours {
                eprintln!("[mcp] kiro agent {} is not Linger's; left as is", path.display());
                continue;
            }
            if current.as_ref() == Some(&body) {
                continue;
            }
        }
        write_mcp_config(&path, &body)?;
        written.push(name.to_string());
    }
    Ok(written)
}

fn ensure_antigravity_mcp(script: &Path) -> Result<(), String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or_else(|| "USERPROFILE/HOME not set".to_string())?;
    let path = PathBuf::from(home).join(".gemini").join("config").join("mcp_config.json");
    ensure_antigravity_mcp_at(&path, script)
}

pub(crate) fn ensure_antigravity_mcp_at(path: &Path, script: &Path) -> Result<(), String> {
    let mut root = if path.is_file() {
        let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if text.trim().is_empty() {
            serde_json::Map::new()
        } else {
            match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(map)) => map,
                _ => serde_json::Map::new(),
            }
        }
    } else {
        serde_json::Map::new()
    };
    let servers = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("{} mcpServers 不是对象", path.display()))?;

    let needs_update = match servers.get(SERVER_NAME) {
        None => true,
        Some(entry) => {
            entry
                .get("env")
                .and_then(|env| env.get("LINGER_CLIENT_ENGINE"))
                .and_then(Value::as_str)
                != Some(crate::platforms::ANTIGRAVITY_PLATFORM)
        }
    };
    if !needs_update {
        return Ok(());
    }
    servers.insert(
        SERVER_NAME.into(),
        external_server_config(script, crate::platforms::ANTIGRAVITY_PLATFORM),
    );
    write_mcp_config(path, &Value::Object(root))
}

fn ensure_codex_mcp(script: &Path) -> Result<(), String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or_else(|| "USERPROFILE/HOME not set".to_string())?;
    let path = PathBuf::from(home).join(".codex").join("config.toml");
    ensure_codex_mcp_at(&path, script)
}

fn ensure_codex_mcp_at(path: &Path, script: &Path) -> Result<(), String> {
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if existing.contains("LINGER_CLIENT_ENGINE") {
        return Ok(());
    }
    let script = path_string(script).replace('\\', "\\\\");
    let block = if existing.contains("[mcp_servers.linger]") {
        "\n[mcp_servers.linger.env]\nLINGER_CLIENT_ENGINE = \"chatgpt\"\n".to_string()
    } else {
        format!(
            "\n[mcp_servers.linger]\ncommand = \"node\"\nargs = [\"{script}\"]\n\n[mcp_servers.linger.env]\nLINGER_CLIENT_ENGINE = \"chatgpt\"\n"
        )
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(&block);
    fs::write(&path, next).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decision_upgrade_replaces_disk_bridge_atomically_and_detects_old_schema(){
        let paths=temp_paths("decision-upgrade");fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(&paths.script_path,"old script").unwrap();write_bridge_atomic(&paths.script_path,SCRIPT_CONTENT).unwrap();assert_eq!(fs::read_to_string(&paths.script_path).unwrap(),SCRIPT_CONTENT);
        let unchanged=fs::metadata(&paths.script_path).unwrap().modified().unwrap();write_bridge_atomic(&paths.script_path,SCRIPT_CONTENT).unwrap();assert_eq!(fs::metadata(&paths.script_path).unwrap().modified().unwrap(),unchanged);
        let old=r#"require('node:readline').createInterface({input:process.stdin}).on('line',s=>{let q=JSON.parse(s);console.log(JSON.stringify({jsonrpc:'2.0',id:q.id,result:q.method==='initialize'?{protocolVersion:'2025-06-18',capabilities:{},serverInfo:{name:'linger',version:'0.1.0'}}:{tools:[{name:'wait_for_user_input',inputSchema:{type:'object',properties:{message:{type:'string'}}}}]}}));});"#;
        write_bridge_atomic(&paths.script_path,old).unwrap();let(ok,_,error)=probe_mcp_stdio(&paths.script_path);assert!(!ok);assert!(error.unwrap().contains("decision schema"));
        write_bridge_atomic(&paths.script_path,SCRIPT_CONTENT).unwrap();let(ok,_,error)=probe_mcp_stdio(&paths.script_path);assert!(ok,"{error:?}");fs::remove_dir_all(paths.cursor_dir).unwrap();
    }

    #[test]
    fn claude_decision_hooks_preserve_user_config_and_are_idempotent() {
        let dir=std::env::temp_dir().join(format!("linger hook 中文 {}",crate::store::gen_id("test")));
        fs::create_dir_all(&dir).unwrap();let file=dir.join("settings.json");let hook=dir.join("bridge with spaces.cjs");
        fs::write(&file,r#"{"model":"user-choice","hooks":{"PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"user-hook"}]}]}}"#).unwrap();
        ensure_claude_decision_hook_at(&file,&hook).unwrap();let first=fs::read_to_string(&file).unwrap();ensure_claude_decision_hook_at(&file,&hook).unwrap();assert_eq!(first,fs::read_to_string(&file).unwrap());
        let value:Value=serde_json::from_str(&first).unwrap();assert_eq!(value["model"],"user-choice");assert_eq!(value["hooks"]["PreToolUse"].as_array().unwrap().len(),2);assert!(first.contains("user-hook"));assert!(!first.contains("bridge with spaces"));
        fs::write(&file,"malformed").unwrap();assert!(ensure_claude_decision_hook_at(&file,&hook).is_err());assert_eq!(fs::read_to_string(&file).unwrap(),"malformed");fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn kiro_agents_are_written_once_and_leave_user_files_alone() {
        let dir = std::env::temp_dir().join(format!(
            "linger-kiro-agents-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let agents = dir.join(".kiro").join("agents");
        let script = Path::new("C:/bridge/linger_mcp_bridge.js");
        let prompt = super::super::workspace::kiro_linger_rules();
        let first = ensure_kiro_agents_at(&agents, script, &prompt).unwrap();
        assert_eq!(first, vec!["linger".to_string(), "linger-acp".to_string()]);
        let terminal: Value =
            serde_json::from_str(&fs::read_to_string(agents.join("linger.json")).unwrap()).unwrap();
        assert_eq!(terminal["name"], "linger");
        assert_eq!(terminal["mcpServers"]["linger"]["env"]["LINGER_CLIENT_ENGINE"], "kiro");
        assert!(terminal["prompt"].as_str().unwrap().contains("wait_for_user_input"));
        let acp: Value =
            serde_json::from_str(&fs::read_to_string(agents.join("linger-acp.json")).unwrap()).unwrap();
        assert_eq!(acp["name"], "linger-acp");
        assert!(acp.get("mcpServers").is_none(), "ACP 进程的 linger 由 session/new 注入");
        assert!(ensure_kiro_agents_at(&agents, script, &prompt).unwrap().is_empty());
        fs::write(agents.join("linger.json"), "{\"name\":\"linger\",\"description\":\"mine\"}").unwrap();
        let again = ensure_kiro_agents_at(&agents, script, &prompt).unwrap();
        assert!(again.is_empty(), "{again:?}");
        assert!(fs::read_to_string(agents.join("linger.json")).unwrap().contains("mine"));
        assert!(!dir.join(".kiro").join("settings").exists(), "不得写全局 mcp.json");
        assert!(!dir.join(".kiro").join("steering").exists(), "不得写全局 steering");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 实机校验用：`LINGER_KIRO_AGENT_OUT=<dir> cargo test --bin linger -- --ignored kiro_agents_emit`，
    /// 再 `kiro-cli agent validate --path <dir>/linger.json`。
    #[test]
    #[ignore]
    fn kiro_agents_emit_for_manual_validation() {
        let Ok(out) = std::env::var("LINGER_KIRO_AGENT_OUT") else {
            return;
        };
        let prompt = super::super::workspace::kiro_linger_rules();
        ensure_kiro_agents_at(Path::new(&out), Path::new("C:/bridge/linger_mcp_bridge.js"), &prompt)
            .unwrap();
    }

    #[test]
    fn kiro_rules_carry_the_wait_contract_without_front_matter() {
        let body = super::super::workspace::kiro_linger_rules();
        assert!(!body.starts_with("---"), "{}", &body[..40.min(body.len())]);
        assert!(body.contains("__WAIT_SUPERSEDED__"));
        assert!(body.contains("User interrupt"));
        assert!(body.contains("Kiro IDE does not load it"));
        assert!(!body.contains("Grok"));
        assert!(!body.contains("linger__wait_for_user_input"));
    }
    #[test]
    fn codex_mcp_creates_a_missing_directory_and_does_not_truncate() {
        let dir = std::env::temp_dir().join(format!(
            "linger-codex-mcp-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let path = dir.join("config.toml");
        ensure_codex_mcp_at(&path, std::path::Path::new("C:/bridge/linger_mcp_bridge.js")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("LINGER_CLIENT_ENGINE = \"chatgpt\""));
        assert!(text.contains("[mcp_servers.linger]"));
        assert!(text.starts_with('\n') || text.contains("command"));
        let kept = "model = \"kept\"\n";
        fs::write(&path, kept).unwrap();
        ensure_codex_mcp_at(&path, std::path::Path::new("C:/bridge/linger_mcp_bridge.js")).unwrap();
        let again = fs::read_to_string(&path).unwrap();
        assert!(again.starts_with("model = \"kept\""));
        assert_eq!(again.matches("LINGER_CLIENT_ENGINE").count(), 1);
        ensure_codex_mcp_at(&path, std::path::Path::new("C:/bridge/other.js")).unwrap();
        let third = fs::read_to_string(&path).unwrap();
        assert_eq!(third, again);
        let _ = fs::remove_dir_all(&dir);
    }
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Shutdown, TcpListener};
    use std::process::{Child, ExitStatus, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Instant;

    fn temp_paths(name: &str) -> McpPaths {
        let dir = std::env::temp_dir().join(format!(
            "linger-mcp-install-test-{}-{}-{}",
            std::process::id(),
            crate::store::now_ms(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        McpPaths::from_cursor_dir(dir)
    }

    #[test]
    fn install_creates_linger_entry_and_preserves_legacy_peer() {
        let paths = temp_paths("preserve-linger");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(
            &paths.mcp_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    (crate::legacy_compat::PEER_NAME): {
                        "command": "node",
                        "args": ["existing-linger-ui-script.js"]
                    }
                },
                "other": true
            }))
            .unwrap(),
        )
        .unwrap();

        let result = install_at(&paths).unwrap();
        assert_eq!(result["installed"], true);
        assert!(is_installed_at(&paths));

        let config = read_mcp_config(&paths.mcp_json).unwrap();
        assert_eq!(
            config["mcpServers"][(crate::legacy_compat::PEER_NAME)],
            json!({ "command": "node", "args": ["existing-linger-ui-script.js"] })
        );
        assert_eq!(
            config["mcpServers"][SERVER_NAME],
            expected_server_config(&paths.script_path)
        );
        assert_eq!(config["other"], true);
        assert_eq!(
            fs::read_to_string(&paths.script_path).unwrap(),
            SCRIPT_CONTENT
        );

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn uninstall_removes_only_linger_assets() {
        let paths = temp_paths("uninstall");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(
            &paths.mcp_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    (crate::legacy_compat::PEER_NAME): { "command": "node", "args": ["keep-me.js"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        install_at(&paths).unwrap();

        let result = uninstall_at(&paths).unwrap();
        assert_eq!(result["installed"], false);
        assert_eq!(result["removedConfig"], true);
        assert_eq!(result["removedScript"], true);

        let config = read_mcp_config(&paths.mcp_json).unwrap();
        assert!(config["mcpServers"].get(SERVER_NAME).is_none());
        assert_eq!(
            config["mcpServers"][(crate::legacy_compat::PEER_NAME)],
            json!({ "command": "node", "args": ["keep-me.js"] })
        );
        assert!(!paths.script_path.exists());

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn install_rejects_invalid_existing_mcp_json_without_writing_script() {
        let paths = temp_paths("invalid-json");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(&paths.mcp_json, "{ not json").unwrap();

        let err = install_at(&paths).unwrap_err();
        assert!(err.contains("parse"));
        assert!(!paths.script_path.exists());
        assert_eq!(fs::read_to_string(&paths.mcp_json).unwrap(), "{ not json");

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn install_creates_missing_config() {
        let paths = temp_paths("missing-config");
        let result = install_at(&paths).unwrap();
        assert_eq!(result["serverName"], SERVER_NAME);

        let config = read_mcp_config(&paths.mcp_json).unwrap();
        assert_eq!(
            config["mcpServers"][SERVER_NAME],
            expected_server_config(&paths.script_path)
        );
        assert!(is_installed_at(&paths));

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn diagnose_reports_legacy_peer_presence_without_requiring_linger() {
        let paths = temp_paths("diagnose");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(
            &paths.mcp_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    (crate::legacy_compat::PEER_NAME): { "command": "node", "args": ["keep-me.js"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let diagnosis = diagnose_at(&paths);
        assert_eq!(diagnosis["ok"], false);
        assert_eq!(diagnosis["diskOk"], false);
        assert_eq!(diagnosis["stdioOk"], false);
        assert!(diagnosis["steps"].as_array().unwrap().len() >= 6);
        assert_eq!(diagnosis["installed"], false);
        assert_eq!(diagnosis["legacyPeerEntryPresent"], true);
        assert_eq!(diagnosis["lingerEntryPresent"], false);
        assert_eq!(diagnosis["peerWaitServers"], json!([(crate::legacy_compat::PEER_NAME)]));
        let peer_step = diagnosis["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["name"] == "同功能 wait MCP")
            .unwrap();
        assert_eq!(peer_step["ok"], false);

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn empty_script_is_never_installed() {
        let paths = temp_paths("empty-script");
        install_at(&paths).unwrap();
        assert!(is_installed_at(&paths));

        fs::write(&paths.script_path, "").unwrap();
        assert!(!is_installed_at(&paths));

        let diagnosis = diagnose_at(&paths);
        assert_eq!(diagnosis["installed"], false);
        assert_eq!(diagnosis["diskOk"], false);
        assert_eq!(diagnosis["scriptEmpty"], true);
        assert_eq!(diagnosis["scriptMatches"], false);
        assert_eq!(diagnosis["stdioOk"], false);
        let stdio = diagnosis["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["name"] == "MCP stdio")
            .unwrap();
        assert_eq!(stdio["ok"], false);
        assert!(stdio["error"].as_str().unwrap().contains("空"));

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn diagnose_stdio_lists_wait_on_builtin_script() {
        if !super::super::no_window_command("node")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            eprintln!("[mcp-stdio] skipped: node 不在 PATH");
            return;
        }
        let paths = temp_paths("stdio-wait");
        install_at(&paths).unwrap();

        let diagnosis = diagnose_at(&paths);
        assert_eq!(diagnosis["diskOk"], true);
        assert_eq!(diagnosis["scriptEmpty"], false);
        assert_eq!(diagnosis["stdioOk"], true);
        assert_eq!(diagnosis["ok"], true);
        let stdio = diagnosis["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["name"] == "MCP stdio")
            .unwrap();
        assert_eq!(stdio["ok"], true);
        assert!(stdio["detail"]
            .as_str()
            .unwrap()
            .contains("wait_for_user_input"));

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn stdio_probe_allows_slow_start_and_keeps_transport_open() {
        if !super::super::no_window_command("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return;
        }
        let paths = temp_paths("stdio-slow-start");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(&paths.script_path, r#"
            const readline = require('readline');
            const rl = readline.createInterface({input:process.stdin});
            rl.on('close',()=>process.exit(0));
            rl.on('line',line=>{
                const req=JSON.parse(line);
                if(req.method==='tools/list')setTimeout(()=>{
                    process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:req.id,
                        result:{tools:[{name:'wait_for_user_input',inputSchema:{type:'object',properties:{decision:{type:'object'}}}}]}})+'\n');
                },3500);
            });
        "#).unwrap();
        let (ok, _, error) = probe_mcp_stdio(&paths.script_path);
        assert!(ok, "Slow but valid MCP handshake must succeed: {error:?}");
        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn diagnose_and_retry_restores_empty_script() {
        let paths = temp_paths("retry-empty");
        install_at(&paths).unwrap();
        fs::write(&paths.script_path, "").unwrap();
        assert!(!is_installed_at(&paths));

        let result = diagnose_and_retry_at(&paths).unwrap();
        assert_eq!(result["repaired"], true);
        assert_eq!(result["diagnosis"]["diskOk"], true);
        assert_eq!(result["diagnosis"]["scriptEmpty"], false);
        assert_eq!(
            fs::read_to_string(&paths.script_path).unwrap(),
            SCRIPT_CONTENT
        );
        assert!(is_installed_at(&paths));
        if super::super::no_window_command("node")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            assert_eq!(result["diagnosis"]["stdioOk"], true);
        }

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    #[test]
    fn uninstall_returns_nested_shape() {
        let paths = temp_paths("nested-uninstall");
        fs::create_dir_all(&paths.cursor_dir).unwrap();
        fs::write(
            &paths.mcp_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    (crate::legacy_compat::PEER_NAME): { "command": "node", "args": ["keep-me.js"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        install_at(&paths).unwrap();
        fs::write(&paths.port_file, "36199").unwrap();

        let result = uninstall_at(&paths).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["uninstall"]["removedMcpJson"], true);
        assert_eq!(result["uninstall"]["bridgeFile"], true);
        assert_eq!(result["uninstall"]["hasLegacyPeerEntry"], true);
        assert_eq!(result["uninstall"]["removedPortFile"], true);

        let _ = fs::remove_dir_all(paths.cursor_dir);
    }

    /// 真实 `~/.cursor` 验收：默认 `#[ignore]` 且需环境变量 `LINGER_REAL_MCP_ACCEPT=1` 双重门禁。
    /// 跑法：`cargo test -- --ignored real_mcp_roundtrip_preserves_legacy_peer --nocapture`。
    /// 全程 install→diagnose→uninstall 往返后**逐字节还原** mcp.json / 脚本 / 端口文件，零残留。
    #[test]
    #[ignore = "real ~/.cursor acceptance; run with LINGER_REAL_MCP_ACCEPT=1"]
    fn real_mcp_roundtrip_preserves_legacy_peer() {
        if std::env::var("LINGER_REAL_MCP_ACCEPT").ok().as_deref() != Some("1") {
            eprintln!("[real-accept] skipped (set LINGER_REAL_MCP_ACCEPT=1 to run)");
            return;
        }
        let paths = McpPaths::default().expect("resolve real ~/.cursor");
        eprintln!("[real-accept] mcp.json = {}", path_string(&paths.mcp_json));

        // 记录原始状态
        let original_raw = fs::read_to_string(&paths.mcp_json).ok();
        let original_legacy_peer = original_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|c| c.get("mcpServers").and_then(|m| m.get((crate::legacy_compat::PEER_NAME))).cloned());
        let original_script = fs::read(&paths.script_path).ok();
        let original_port = fs::read(&paths.port_file).ok();
        assert!(
            original_legacy_peer.is_some(),
            "[real-accept] 前置：真实 mcp.json 应含 linger 条目"
        );

        // install
        let install = install_at(&paths).expect("install_at");
        assert_eq!(install["installed"], true);
        assert!(is_installed_at(&paths));
        // install 后 linger 不变
        let after_install = read_mcp_config(&paths.mcp_json).unwrap();
        assert_eq!(
            after_install["mcpServers"][(crate::legacy_compat::PEER_NAME)],
            original_legacy_peer.clone().unwrap(),
            "[real-accept] install 改动了 linger 条目"
        );

        // diagnose（app 未运行，bridge 不可达属正常；只校验 linger 契约与 steps）
        let diag = diagnose_at(&paths);
        assert_eq!(diag["lingerEntryMatches"], true);
        assert!(diag["steps"].as_array().unwrap().len() >= 5);
        eprintln!(
            "[real-accept] diagnose ok={} steps={}",
            diag["ok"],
            diag["steps"].as_array().unwrap().len()
        );

        // uninstall
        let uninstall = uninstall_at(&paths).expect("uninstall_at");
        assert_eq!(uninstall["uninstall"]["removedMcpJson"], true);
        assert_eq!(uninstall["uninstall"]["hasLegacyPeerEntry"], true);
        let after_uninstall = read_mcp_config(&paths.mcp_json).unwrap();
        assert!(after_uninstall["mcpServers"].get("linger").is_none());
        assert_eq!(
            after_uninstall["mcpServers"][(crate::legacy_compat::PEER_NAME)],
            original_legacy_peer.clone().unwrap(),
            "[real-accept] uninstall 改动了 linger 条目"
        );

        // 逐字节还原
        match &original_raw {
            Some(raw) => fs::write(&paths.mcp_json, raw).unwrap(),
            None => {
                let _ = fs::remove_file(&paths.mcp_json);
            }
        }
        match &original_script {
            Some(bytes) => fs::write(&paths.script_path, bytes).unwrap(),
            None => {
                let _ = fs::remove_file(&paths.script_path);
            }
        }
        match &original_port {
            Some(bytes) => fs::write(&paths.port_file, bytes).unwrap(),
            None => {
                let _ = fs::remove_file(&paths.port_file);
            }
        }

        // 断言还原成功
        assert_eq!(fs::read_to_string(&paths.mcp_json).ok(), original_raw);
        eprintln!("[real-accept] restored mcp.json byte-identical");
    }

    #[test]
    fn install_allowed_respects_env_and_manual_trigger() {
        let prev = std::env::var("LINGER_MCP_AUTOINSTALL").ok();
        std::env::set_var("LINGER_MCP_AUTOINSTALL", "0");
        assert!(!install_allowed(None));
        assert!(install_allowed(Some(&json!({ "trigger": "manual" }))));
        assert!(install_allowed(Some(&json!({ "confirm": true }))));
        std::env::set_var("LINGER_MCP_AUTOINSTALL", "1");
        assert!(install_allowed(None));
        if let Some(v) = prev {
            std::env::set_var("LINGER_MCP_AUTOINSTALL", v);
        } else {
            std::env::remove_var("LINGER_MCP_AUTOINSTALL");
        }
    }

    /// 真启 `node` 的 MCP stdio 夹具：把内置脚本落到临时目录后拉起子进程，
    /// stdout 按行收进 channel，stderr 整体归集（用于断言日志没污染 stdout）。
    struct NodeBridge {
        child: Child,
        dir: PathBuf,
        stdout_lines: Receiver<String>,
        stderr_text: Receiver<String>,
    }

    impl NodeBridge {
        /// node 不在 PATH（或不可执行）时返回 `None` 并打印跳过原因。
        fn spawn(label: &str) -> Option<Self> {
            Self::spawn_with_env(label, &[])
        }

        /// 带额外环境变量地起脚本。用得上的两个：`LINGER_BRIDGE_PORT_FILE` 把端口文件挪出
        /// cwd（验发现顺序），`WORKSPACE_FOLDER_PATHS` 模拟 Cursor 告知的工作区。
        fn spawn_with_env(label: &str, env: &[(&str, String)]) -> Option<Self> {
            match super::super::no_window_command("node").arg("--version").output() {
                Ok(output) if output.status.success() => {}
                Ok(output) => {
                    eprintln!(
                        "[mcp-stdio] skipped: `node --version` 退出码 {:?}",
                        output.status.code()
                    );
                    return None;
                }
                Err(e) => {
                    eprintln!("[mcp-stdio] skipped: node 不在 PATH（{e}）");
                    return None;
                }
            }

            let paths = temp_paths(label);
            fs::create_dir_all(&paths.cursor_dir).expect("mkdir temp cursor dir");
            fs::write(&paths.script_path, SCRIPT_CONTENT).expect("write bridge script");
            // 用 `LINGER_BRIDGE_PORT_FILE` 把端口文件显式钉到本用例自己的临时目录：脚本的
            // 发现顺序是「显式覆盖 → ~/.cursor 规范位置 → cwd」，不说清楚就可能连上用户
            // **真正在跑**的 Linger，在真 app 里挂出幽灵连接。
            //
            // 覆盖路径此刻还没有文件（假/真 bridge 都还没绑端口），而脚本一起来就会拿保活
            // 连接去找 bridge，找不到就继续往下试规范位置——所以先放一个必定连不上的占位。
            // 各用例随后会把这个文件覆盖成自己 bridge 的真实端口。
            let port_file = env
                .iter()
                .find(|(key, _)| *key == "LINGER_BRIDGE_PORT_FILE")
                .map(|(_, value)| PathBuf::from(value))
                .unwrap_or_else(|| paths.cursor_dir.join(".linger-port"));
            if let Some(parent) = port_file.parent() {
                fs::create_dir_all(parent).expect("mkdir port file dir");
            }
            fs::write(&port_file, "1").expect("write placeholder port");

            // Redirected stdio alone still allocates Windows Terminal/console
            // hosts. Test transports must use the same windowless launch as the app.
            let mut command = super::super::no_window_command("node");
            command
                .arg(&paths.script_path)
                .current_dir(&paths.cursor_dir)
                .env("LINGER_BRIDGE_PORT_FILE", &port_file)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (key, value) in env {
                command.env(key, value);
            }
            let mut child = command.spawn().expect("spawn node bridge");

            let stdout = child.stdout.take().expect("child stdout");
            let (line_tx, stdout_lines) = mpsc::channel::<String>();
            thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if line_tx.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            });

            let stderr = child.stderr.take().expect("child stderr");
            let (err_tx, stderr_text) = mpsc::channel::<String>();
            thread::spawn(move || {
                let mut buf = String::new();
                let _ = BufReader::new(stderr).read_to_string(&mut buf);
                let _ = err_tx.send(buf);
            });

            Some(Self {
                child,
                dir: paths.cursor_dir,
                stdout_lines,
                stderr_text,
            })
        }

        fn send_line(&mut self, payload: &Value) {
            let stdin = self.child.stdin.as_mut().expect("child stdin");
            writeln!(stdin, "{payload}").expect("write stdin line");
            stdin.flush().expect("flush stdin");
        }

        /// 原样返回一行 stdout（保留行尾），用于断言 NDJSON 帧形状。
        fn recv_raw_line(&self) -> String {
            self.stdout_lines
                .recv_timeout(Duration::from_secs(10))
                .expect("10s 内未从 stdout 收到 NDJSON 响应")
        }

        /// 断言给定时间窗内 stdout 一个字都没有（用于「不该有响应/通知」的用例）。
        fn expect_silence(&self, window: Duration) {
            if let Ok(line) = self.stdout_lines.recv_timeout(window) {
                panic!("这段时间内 stdout 不应有任何输出，却收到: {line}");
            }
        }

        fn recv_message(&self) -> Value {
            let raw = self.recv_raw_line();
            assert_ndjson_frame(&raw);
            serde_json::from_str(raw.trim_end()).expect("响应必须是合法 JSON")
        }

        /// 关闭 stdin 并等待退出；返回退出状态、stdout 残余行、stderr 全文。
        fn close_and_wait(&mut self) -> (ExitStatus, Vec<String>, String) {
            drop(self.child.stdin.take());

            let deadline = Instant::now() + Duration::from_secs(10);
            let status = loop {
                match self.child.try_wait().expect("try_wait node bridge") {
                    Some(status) => break status,
                    None if Instant::now() >= deadline => {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        panic!("stdin 关闭后 bridge 未退出");
                    }
                    None => thread::sleep(Duration::from_millis(20)),
                }
            };

            let mut rest = Vec::new();
            while let Ok(line) = self.stdout_lines.recv_timeout(Duration::from_millis(200)) {
                rest.push(line);
            }
            let stderr_text = self
                .stderr_text
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_default();
            (status, rest, stderr_text)
        }
    }

    impl Drop for NodeBridge {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn assert_ndjson_frame(raw: &str) {
        assert!(
            !raw.contains("Content-Length"),
            "NDJSON 帧不应出现 Content-Length 头: {raw:?}"
        );
        assert!(raw.ends_with('\n'), "NDJSON 帧必须以换行结尾: {raw:?}");
        assert_eq!(raw.matches('\n').count(), 1, "一条消息只能占一行: {raw:?}");
        assert!(!raw.contains('\r'), "NDJSON 帧不应含 CR: {raw:?}");
        assert!(
            raw.trim_end().starts_with('{'),
            "行首必须直接是 JSON 对象: {raw:?}"
        );
    }

    /// Task 1 契约（真启 node 的 stdio 集成测试）：initialize 握手走规范 NDJSON ——
    /// 单行响应、无 Content-Length 头、stdout 只有 MCP 消息、日志在 stderr、
    /// stdin 关闭即 `exit(0)`。node 不在 PATH 时跳过并打印原因。
    #[test]
    fn node_stdio_handshake_speaks_ndjson_without_content_length() {
        let Some(mut bridge) = NodeBridge::spawn("ndjson-handshake") else {
            return;
        };

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "linger-stdio-test", "version": "0.0.0" }
            }
        }));

        let raw = bridge.recv_raw_line();
        assert_ndjson_frame(&raw);
        let response: Value = serde_json::from_str(raw.trim_end()).expect("响应必须是合法 JSON");
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], 1);
        assert!(
            response.get("error").is_none(),
            "initialize 不应返回错误: {response}"
        );
        assert_eq!(response["result"]["serverInfo"]["name"], SERVER_NAME);
        assert!(
            response["result"]["protocolVersion"]
                .as_str()
                .is_some_and(|v| !v.is_empty()),
            "initialize 应返回 protocolVersion: {response}"
        );

        let (status, extra_stdout, stderr_text) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0), "stdin 关闭后应 exit(0)");
        assert!(
            extra_stdout.is_empty(),
            "stdout 出现了非 MCP 消息的输出: {extra_stdout:?}"
        );
        assert!(
            stderr_text.contains("[linger-mcp]"),
            "日志应写 stderr: {stderr_text:?}"
        );
    }

    /// NDJSON 批消息：单行 JSON-RPC 数组逐条处理，请求逐条回单行响应，通知不回。
    #[test]
    fn node_stdio_handles_jsonrpc_batch_array() {
        let Some(mut bridge) = NodeBridge::spawn("ndjson-batch") else {
            return;
        };

        bridge.send_line(&json!([
            { "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": 2, "method": "tools/list" }
        ]));

        let messages = [bridge.recv_message(), bridge.recv_message(), bridge.recv_message()];
        let notices: Vec<_> = messages.iter().filter(|message| message.get("id").is_none()).collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["method"], "notifications/tools/list_changed");
        let responses: Vec<_> = messages.iter().filter(|message| message.get("id").is_some()).collect();
        assert_eq!(responses.len(), 2);
        let first = responses[0];
        let second = responses[1];
        assert_eq!(first["id"], 1);
        assert_eq!(first["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(second["id"], 2);
        assert_eq!(second["result"]["tools"][0]["name"], "wait_for_user_input");

        let (status, extra_stdout, _) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0), "stdin 关闭后应 exit(0)");
        assert!(
            extra_stdout.is_empty(),
            "通知不应产生响应，也不应有额外 stdout: {extra_stdout:?}"
        );
    }

    /// 与 linger_mcp_bridge.js 的 LATEST_PROTOCOL_VERSION 对齐（由下面的漂移断言守住）。
    const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

    /// 服务端声明支持的协议版本（新到旧），与脚本里的 SUPPORTED_PROTOCOL_VERSIONS 一致。
    const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
        LATEST_PROTOCOL_VERSION,
        "2025-06-18",
        "2025-03-26",
        "2024-11-05",
        "2024-10-07",
    ];

    /// 跑一次真实 initialize 往返并返回 `result`；node 不在 PATH 时返回 `None`。
    fn negotiate_protocol_version(label: &str, requested: Option<&str>) -> Option<Value> {
        let mut bridge = NodeBridge::spawn(label)?;

        let mut params = json!({
            "capabilities": {},
            "clientInfo": { "name": "linger-stdio-test", "version": "0.0.0" }
        });
        if let Some(version) = requested {
            params["protocolVersion"] = json!(version);
        }
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": params
        }));

        let response = bridge.recv_message();
        assert_eq!(response["id"], 1);
        assert!(
            response.get("error").is_none(),
            "initialize 不应返回错误: {response}"
        );

        let (status, extra_stdout, _) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0), "stdin 关闭后应 exit(0)");
        assert!(
            extra_stdout.is_empty(),
            "stdout 出现了非 MCP 消息的输出: {extra_stdout:?}"
        );
        Some(response["result"].clone())
    }

    /// Task 2 契约：客户端请求的版本落在支持列表内时，initialize 必须原样回显该版本。
    #[test]
    fn node_stdio_initialize_echoes_supported_protocol_version() {
        for requested in SUPPORTED_PROTOCOL_VERSIONS {
            let Some(result) =
                negotiate_protocol_version(&format!("negotiate-{requested}"), Some(requested))
            else {
                return;
            };
            assert_eq!(
                result["protocolVersion"], requested,
                "支持的版本应原样回显: requested={requested} result={result}"
            );
            assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
            assert!(
                result["capabilities"]["tools"].is_object(),
                "initialize 应声明 tools 能力: {result}"
            );
        }
    }

    /// Task 2 契约：不支持或缺失的 protocolVersion 回落到服务端最新版本，且不报错。
    #[test]
    fn node_stdio_initialize_falls_back_to_latest_protocol_version() {
        assert!(
            SCRIPT_CONTENT.contains(&format!(
                "const LATEST_PROTOCOL_VERSION = \"{LATEST_PROTOCOL_VERSION}\";"
            )),
            "脚本里的 LATEST_PROTOCOL_VERSION 与测试常量已漂移"
        );

        let Some(unsupported) =
            negotiate_protocol_version("negotiate-unsupported", Some("2099-01-01"))
        else {
            return;
        };
        assert_eq!(
            unsupported["protocolVersion"], LATEST_PROTOCOL_VERSION,
            "未知版本应回落到最新支持版本: {unsupported}"
        );

        let Some(missing) = negotiate_protocol_version("negotiate-missing", None) else {
            return;
        };
        assert_eq!(
            missing["protocolVersion"], LATEST_PROTOCOL_VERSION,
            "缺失 protocolVersion 应回落到最新支持版本: {missing}"
        );
    }

    fn is_keepalive_hello(line: &str) -> bool {
        serde_json::from_str::<Value>(line)
            .map(|frame| frame["type"] == "bridgeHello" && frame["payload"]["role"] == "keepalive")
            .unwrap_or(false)
    }

    /// 假的 app 侧 bridge：默认只 accept + 收帧**不回包**（让 wait 一直挂着），
    /// 需要时可用 `take_writer()` 主动回 resolve 帧。端口写进子进程 cwd 的 `.linger-port`。
    struct FakeBridge {
        frames: Receiver<String>,
        writers: Receiver<TcpStream>,
    }

    impl FakeBridge {
        fn start(dir: &Path) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake bridge");
            let port = listener.local_addr().expect("fake bridge addr").port();
            let (frame_tx, frames) = mpsc::channel::<String>();
            let (writer_tx, writers) = mpsc::channel::<TcpStream>();

            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { break };
                    let Ok(writer) = stream.try_clone() else {
                        break;
                    };
                    let frame_tx = frame_tx.clone();
                    let writer_tx = writer_tx.clone();
                    thread::spawn(move || {
                        // 保活连接（进程一起来就连上，只发 bridgeHello + ping）和具体等待无关。
                        // 假 bridge 必须无视它：否则它的 writer 会被 take_writer 当成等待那条
                        // 连接领走，resolve 就写去了错误的 socket，等待端永远收不到回复。
                        let mut writer = Some(writer);
                        let mut keepalive = false;
                        for line in BufReader::new(stream).lines() {
                            let Ok(line) = line else { break };
                            if line.trim().is_empty() {
                                continue;
                            }
                            if keepalive {
                                continue;
                            }
                            if writer.is_some() && is_keepalive_hello(&line) {
                                keepalive = true;
                                continue;
                            }
                            if let Some(writer) = writer.take() {
                                if writer_tx.send(writer).is_err() {
                                    break;
                                }
                            }
                            if frame_tx.send(line).is_err() {
                                break;
                            }
                        }
                    });
                }
            });

            // Keep the placeholder valid until the real port replaces it.
            // Truncating it in place lets the Node keepalive read an empty
            // override and fall through to the user's real Linger instance.
            let staged_port = dir.join(".linger-port.ready");
            fs::write(&staged_port, port.to_string()).expect("stage .linger-port");
            fs::rename(&staged_port, dir.join(".linger-port")).expect("publish .linger-port atomically");
            Self { frames, writers }
        }

        fn recv_frame(&self) -> Value {
            let line = self
                .frames
                .recv_timeout(Duration::from_secs(10))
                .expect("10s 内未收到 bridge 帧");
            serde_json::from_str(&line).expect("bridge 帧必须是合法 JSON")
        }

        fn take_writer(&self) -> TcpStream {
            self.writers
                .recv_timeout(Duration::from_secs(10))
                .expect("10s 内没有 MCP 端连上假 bridge")
        }
    }

    /// Task 3 契约：`tools/call` 在途时消息循环不得阻塞 —— ping / tools/list 必须照常应答。
    /// （`wait_for_user_input` 正常就是挂几分钟，阻塞等于对客户端装死。）
    #[test]
    fn node_stdio_stays_responsive_while_tool_call_pending() {
        let Some(mut bridge) = NodeBridge::spawn("responsive-while-pending") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge
            .send_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }));
        assert_eq!(bridge.recv_message()["id"], 1);

        // 这条会一直挂着：假 bridge 只收不回。
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "hang" } }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(
            wait["type"], "waitRequest",
            "工具应已把 wait 推给 app: {wait}"
        );
        assert_eq!(wait["payload"]["message"], "hang");

        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }));
        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }));

        let ping = bridge.recv_message();
        assert_eq!(ping["id"], 3, "ping 应在挂起的 tools/call 之前返回: {ping}");
        assert_eq!(ping["result"], json!({}), "ping 必须回空 result: {ping}");
        let list = bridge.recv_message();
        assert_eq!(
            list["id"], 4,
            "tools/list 应在挂起的 tools/call 之前返回: {list}"
        );
        assert_eq!(list["result"]["tools"][0]["name"], "wait_for_user_input");
    }

    /// Task 3 契约：通知（无 id）一律不回响应，未知通知只记 stderr，且不影响后续请求。
    #[test]
    fn node_stdio_never_responds_to_notifications() {
        let Some(mut bridge) = NodeBridge::spawn("notifications") else {
            return;
        };

        bridge.send_line(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/whatever",
            "params": { "a": 1 }
        }));
        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 9, "method": "ping" }));

        let schema_notice = bridge.recv_message();
        assert_eq!(schema_notice["method"], "notifications/tools/list_changed");
        assert!(schema_notice.get("id").is_none());
        let response = bridge.recv_message();
        assert_eq!(
            response["id"], 9,
            "通知不该产生响应，首条响应应是 ping: {response}"
        );
        assert_eq!(response["result"], json!({}));

        let (status, extra_stdout, stderr_text) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0));
        assert!(
            extra_stdout.is_empty(),
            "通知产生了多余 stdout: {extra_stdout:?}"
        );
        assert!(
            stderr_text.contains("client initialized"),
            "initialized 通知应记 stderr: {stderr_text:?}"
        );
        assert!(
            stderr_text.contains("ignoring notification: notifications/whatever"),
            "未知通知应记 stderr: {stderr_text:?}"
        );
    }

    /// Task 4 契约：协议级参数问题回 `-32602`，并且发生在**建连接之前**
    /// （否则「缺 message」会被报成「连不上 bridge」）。
    #[test]
    fn node_stdio_rejects_invalid_tool_params_before_connecting() {
        let Some(mut bridge) = NodeBridge::spawn("invalid-params") else {
            return;
        };

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "not_a_tool", "arguments": { "message": "x" } }
        }));
        let unknown_tool = bridge.recv_message();
        assert_eq!(
            unknown_tool["error"]["code"], -32602,
            "未知工具应回 Invalid params: {unknown_tool}"
        );

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": {} }
        }));
        let missing_message = bridge.recv_message();
        assert_eq!(
            missing_message["error"]["code"], -32602,
            "缺 message 应回 Invalid params: {missing_message}"
        );
        let detail = missing_message["error"]["message"]
            .as_str()
            .unwrap_or_default();
        assert!(
            detail.contains("message"),
            "错误文案应点明缺 message: {detail}"
        );
        assert!(
            !detail.contains("bridge"),
            "校验必须先于建连接，不该出现连接类错误: {detail}"
        );
    }

    /// Task 4 契约：工具**执行**失败（bridge 不可达）回 `result.isError = true`，
    /// 而不是 JSON-RPC error —— 模型要能读到失败原因。
    #[test]
    fn node_stdio_reports_tool_execution_failure_as_is_error() {
        let Some(mut bridge) = NodeBridge::spawn("tool-exec-failure") else {
            return;
        };
        // 绑完立刻释放：这个端口上没人监听，连接必被拒。
        let dead_port = TcpListener::bind(("127.0.0.1", 0))
            .expect("bind probe port")
            .local_addr()
            .expect("probe addr")
            .port();
        fs::write(bridge.dir.join(".linger-port"), dead_port.to_string()).unwrap();

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "anyone home?" } }
        }));

        let response = bridge.recv_message();
        assert!(
            response.get("error").is_none(),
            "执行失败不该回 JSON-RPC error: {response}"
        );
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.contains("bridge"),
            "isError 文案应点明 bridge 不可达: {text}"
        );
    }

    /// Linger 重启掐断已连上的 socket：脚本用同一条身份再发 waitRequest，模型看不到失败。
    #[test]
    fn node_stdio_resends_wait_after_bridge_socket_closes() {
        let Some(mut bridge) = NodeBridge::spawn_with_env(
            "reconnect-after-close",
            &[
                ("LINGER_RECONNECT_POLL_MS", "50".into()),
                ("LINGER_RECONNECT_GIVE_UP_MS", "8000".into()),
            ],
        ) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "还在等", "title": "对话分组问题", "sessionId": "mcp-7-101" }
            }
        }));

        let first_writer = fake.take_writer();
        let first = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(first["payload"]["sessionId"], "mcp-7-101");
        assert_eq!(first["payload"]["message"], "还在等");
        let request_id = first["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        first_writer.shutdown(Shutdown::Both).ok();
        drop(first_writer);

        let second = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(
            second["payload"]["requestId"], request_id,
            "重连必须带同一条 requestId"
        );
        assert_eq!(second["payload"]["sessionId"], "mcp-7-101");
        assert_eq!(second["payload"]["message"], "还在等");
        assert_eq!(second["payload"]["title"], "对话分组问题");
        bridge.expect_silence(Duration::from_millis(80));

        let mut second_writer = fake.take_writer();
        resolve_wait(&mut second_writer, &request_id, "回来了");
        let response = bridge.recv_message();
        assert!(response.get("error").is_none(), "{response}");
        assert!(response["result"].get("isError").is_none(), "{response}");
        assert_eq!(response["result"]["content"][0]["text"], "回来了");
        assert_eq!(
            response["result"]["structuredContent"]["sessionId"],
            "mcp-7-101"
        );
    }

    /// 重连窗口用尽仍连不上：再把失败交给模型，文案与今天「bridge closed」同一句。
    #[test]
    fn node_stdio_gives_up_reconnect_and_reports_bridge_closed() {
        let Some(mut bridge) = NodeBridge::spawn_with_env(
            "reconnect-give-up",
            &[
                ("LINGER_RECONNECT_POLL_MS", "40".into()),
                ("LINGER_RECONNECT_GIVE_UP_MS", "700".into()),
            ],
        ) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "hang" } }
        }));
        let _writer = fake.take_writer();
        assert_eq!(recv_wait_requests(&fake, 1)[0]["type"], "waitRequest");
        let dead = TcpListener::bind(("127.0.0.1", 0))
            .expect("bind dead port")
            .local_addr()
            .expect("dead addr")
            .port();
        fs::write(bridge.dir.join(".linger-port"), dead.to_string()).unwrap();
        _writer.shutdown(Shutdown::Both).ok();
        drop(_writer);

        let response = bridge.recv_message();
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.contains("linger bridge closed before resolving"),
            "用尽重连后应回原来的 close 文案: {text}"
        );
    }

    /// Task 4 契约：tools/list 暴露 title / outputSchema / annotations。
    #[test]
    fn node_stdio_tool_declares_title_followups_output_schema_and_annotations() {
        let Some(mut bridge) = NodeBridge::spawn("tool-contract") else {
            return;
        };
        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        let tool = bridge.recv_message()["result"]["tools"][0].clone();

        assert_eq!(tool["name"], "wait_for_user_input");
        assert_eq!(tool["title"], "Wait for user input");
        assert_eq!(tool["inputSchema"]["required"], json!(["message", "followups"]));
        assert_eq!(tool["outputSchema"]["type"], "object");
        assert_eq!(
            tool["outputSchema"]["required"],
            json!(["requestId", "sessionId", "text"])
        );
        for key in ["requestId", "sessionId", "text", "images"] {
            assert!(
                tool["outputSchema"]["properties"][key].is_object(),
                "outputSchema 缺 {key}: {tool}"
            );
        }
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
    }

    /// Task 4 契约：resolve 后既回 text content，也回与 outputSchema 对齐的 structuredContent。
    #[test]
    fn node_stdio_tool_call_returns_structured_content_on_resolve() {
        let Some(mut bridge) = NodeBridge::spawn("tool-resolve") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "需要确认吗？", "sessionId": "mcp-7-102" }
            }
        }));

        let mut writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        assert_eq!(wait["payload"]["sessionId"], "mcp-7-102");
        assert_eq!(wait["payload"]["message"], "需要确认吗？");
        let request_id = wait["payload"]["requestId"]
            .as_str()
            .expect("waitRequest 应带 requestId")
            .to_string();

        writeln!(
            writer,
            "{}",
            json!({
                "type": "resolve",
                "requestId": request_id,
                "payload": { "text": "确认", "images": [] }
            })
        )
        .unwrap();
        writer.flush().unwrap();

        let response = bridge.recv_message();
        assert!(response.get("error").is_none(), "{response}");
        let result = &response["result"];
        assert!(
            result.get("isError").is_none(),
            "成功不该带 isError: {result}"
        );
        assert_eq!(result["content"][0]["type"], "text");
        assert_eq!(result["content"][0]["text"], "确认");
        assert_eq!(result["structuredContent"]["text"], "确认");
        assert_eq!(result["structuredContent"]["sessionId"], "mcp-7-102");
        assert_eq!(result["structuredContent"]["requestId"], request_id);
    }

    /// 每条连接都会先发 `bridgeHello`，并发调用时两条连接的帧是交错的，
    /// 所以按类型过滤着收。
    fn recv_wait_requests(fake: &FakeBridge, count: usize) -> Vec<Value> {
        let mut waits = Vec::new();
        while waits.len() < count {
            let frame = fake.recv_frame();
            if frame["type"] == "waitRequest" {
                waits.push(frame);
            }
        }
        waits
    }

    fn resolve_wait(writer: &mut TcpStream, request_id: &str, text: &str) {
        writeln!(
            writer,
            "{}",
            json!({
                "type": "resolve",
                "requestId": request_id,
                "payload": { "text": text, "images": [] }
            })
        )
        .unwrap();
        writer.flush().unwrap();
    }

    fn wait_session_of(frame: &Value) -> String {
        frame["payload"]["sessionId"]
            .as_str()
            .expect("waitRequest 应带 sessionId")
            .to_string()
    }

    /// 一个 Cursor 窗口里的所有对话共用同一个 MCP server 进程。会话号如果按进程发
    /// （`mcp-<pid>`），每个对话都会折叠进同一个 Linger 标签：桌面上只显示一个会话，
    /// 其余对话的等待全排在它队列里。并发在途的等待必须拿到互不相同的 sessionId。
    #[test]
    fn node_stdio_gives_parallel_conversations_distinct_sessions() {
        let Some(mut bridge) = NodeBridge::spawn("parallel-sessions") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        for id in 1..=3 {
            bridge.send_line(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "wait_for_user_input",
                    "arguments": { "message": format!("对话 {id}") }
                }
            }));
        }

        let waits = recv_wait_requests(&fake, 3);
        let sessions: Vec<String> = waits.iter().map(wait_session_of).collect();
        let unique: HashSet<&String> = sessions.iter().collect();
        assert_eq!(
            unique.len(),
            3,
            "并发的三个对话必须落在三个 Linger 标签上，实际: {sessions:?}"
        );
    }

    /// 没带 sessionId 的调用一律拿**全新**的号：它只可能来自一条新对话——同一条对话的下一次
    /// 等待会把回复里回带的 sessionId 传回来钉死绑定。曾经的「复用刚释放的号」会把 A 对话
    /// 空闲下来的号发给 B 对话的首条等待，app 端认出 B 的身份后把 A 的整段历史并进 B
    /// （2026-09-07 真机）。
    #[test]
    fn node_stdio_mints_a_fresh_session_unless_the_caller_pins_it() {
        let Some(mut bridge) = NodeBridge::spawn("session-fresh") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "第一问" } }
        }));
        let mut writer = fake.take_writer();
        let first = recv_wait_requests(&fake, 1).remove(0);
        let session = wait_session_of(&first);
        resolve_wait(
            &mut writer,
            first["payload"]["requestId"].as_str().expect("requestId"),
            "回复一",
        );

        let response = bridge.recv_message();
        assert_eq!(response["result"]["content"][0]["text"], "回复一");
        assert_eq!(
            response["result"]["structuredContent"]["sessionId"],
            session
        );
        let hint = response["result"]["content"][1]["text"]
            .as_str()
            .expect("自动分配会话时必须回带绑定提示");
        assert!(
            hint.contains(&session),
            "绑定提示要带上 sessionId 原文: {hint}"
        );

        // 另一条对话的首条等待（没带 sessionId）：不能捡到刚释放的号。
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "别的对话" } }
        }));
        // 每条等待各开一条连接，回包要写到它自己那条 socket 上。
        let mut second_writer = fake.take_writer();
        let second = recv_wait_requests(&fake, 1).remove(0);
        assert_ne!(
            wait_session_of(&second),
            session,
            "没带 sessionId 的调用必须拿全新的号，不能复用刚释放的: {second}"
        );
        assert_eq!(
            second["payload"]["sessionAuto"], true,
            "自动发的号要如实标 sessionAuto"
        );
        resolve_wait(
            &mut second_writer,
            second["payload"]["requestId"].as_str().expect("requestId"),
            "回复二",
        );
        assert_eq!(
            bridge.recv_message()["result"]["content"][0]["text"],
            "回复二"
        );

        // 原对话把回带的 sessionId 传回来：钉在原来的号上，且不再算自动发号。
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "第二问", "sessionId": session }
            }
        }));
        let third = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(
            wait_session_of(&third),
            session,
            "传回 sessionId 的等待要回到原来的标签: {third}"
        );
        assert_eq!(
            third["payload"]["sessionAuto"], false,
            "调用方钉的号不是自动发的"
        );
    }

    /// 队列里出现 `count` 个会话之前一直轮询；超时就把当前快照打出来再 panic。
    fn await_sessions(wait: &crate::wait::WaitState, count: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = wait.snapshot(None);
            let counts = snapshot["sessionQueueCounts"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if counts.len() >= count {
                let mut sessions: Vec<String> = counts.keys().cloned().collect();
                sessions.sort();
                return sessions;
            }
            if Instant::now() >= deadline {
                panic!("10s 内队列没有攒够 {count} 个会话，实际快照: {snapshot}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// 端到端（真 node 脚本 + 真 bridge + 真等待队列，不起 Tauri app）：
    /// 一个 Cursor 窗口 = 一个 MCP server 进程，窗口里并排两个对话 = 两条并发 tools/call。
    ///
    /// 这条链路是「桌面能看到几个会话、每个会话能不能各自聊回 Cursor」的全部依据，
    /// 断言三件事：两个对话落在两个会话上；分别回话时各自命中自己那条等待；回给 A 的
    /// 内容不会串到 B 的 MCP 调用上。
    #[test]
    fn parallel_chats_reach_independent_sessions_through_the_real_bridge() {
        let Some(mut node) = NodeBridge::spawn("e2e-parallel-sessions") else {
            return;
        };
        let wait = crate::wait::WaitState::default();
        let _server =
            crate::bridge::start_with_port_file(wait.clone(), node.dir.join(".linger-port"), None)
                .expect("start real bridge");

        for id in 1..=2 {
            node.send_line(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "wait_for_user_input",
                    "arguments": {
                        "message": format!("对话 {id} 的问题"),
                        "title": format!("Chat {id}")
                    }
                }
            }));
        }

        let sessions = await_sessions(&wait, 2);
        assert_eq!(
            sessions.len(),
            2,
            "两个并发对话必须落在两个独立会话上: {sessions:?}"
        );

        // 每个会话各自回话：resolve 必须只唤醒它自己那条 MCP 调用。
        let mut answered = Vec::new();
        for (n, session) in sessions.iter().enumerate() {
            let reply = format!("给 {session} 的回复");
            assert!(
                wait.resolve_front(session, reply.clone(), Vec::new())
                    .is_some(),
                "会话 {session} 应有可 resolve 的等待"
            );

            let response = node.recv_message();
            assert!(response.get("error").is_none(), "{response}");
            let result = &response["result"];
            assert_eq!(
                result["content"][0]["text"], reply,
                "回复串台了：会话 {session} 的内容没回到它自己的调用上"
            );
            assert_eq!(
                result["structuredContent"]["sessionId"], *session,
                "结构化结果里的 sessionId 必须是这条等待自己的"
            );
            answered.push(response["id"].clone());

            let remaining = wait.snapshot(None)["queueLength"].as_u64().unwrap_or(0);
            assert_eq!(
                remaining as usize,
                1 - n,
                "resolve 只该摘掉自己那条等待: {session}"
            );
        }

        answered.sort_by_key(|id| id.as_i64().unwrap_or_default());
        assert_eq!(
            answered,
            vec![json!(1), json!(2)],
            "两条 tools/call 都要各自收到响应"
        );
    }

    fn await_bridge_connected(wait: &crate::wait::WaitState, expected: bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while wait.bridge_connected() != expected {
            assert!(Instant::now() < deadline, "10s 内 {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// bridgeConnected 表达的是「Cursor 这侧接上了没有」，桌面用它决定是显示工作区还是
    /// 「等待环境 / 桥接未连通」。等待连接是用完即弃的，所以不能拿它当依据：所有对话都在
    /// 思考、没有等待挂起的那段时间照样应当是已连接。
    #[test]
    fn bridge_stays_connected_between_waits() {
        let Some(mut node) = NodeBridge::spawn("e2e-keepalive") else {
            return;
        };
        let wait = crate::wait::WaitState::default();
        let _server =
            crate::bridge::start_with_port_file(wait.clone(), node.dir.join(".linger-port"), None)
                .expect("start real bridge");

        // 一次 tools/call 都还没发过，只要 MCP server 进程活着就该算连上。
        await_bridge_connected(&wait, true, "保活连接没有连上 bridge");

        node.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "问题" } }
        }));
        let sessions = await_sessions(&wait, 1);
        assert!(wait
            .resolve_front(&sessions[0], "回复".into(), Vec::new())
            .is_some());
        assert_eq!(node.recv_message()["result"]["content"][0]["text"], "回复");

        // 等待结束、它那条连接关掉之后，仍然算连接着。
        thread::sleep(Duration::from_millis(300));
        assert!(
            wait.bridge_connected(),
            "等待结束后不该退回「桥接未连通」——用户会看到 Cursor 明明连着却说没连上"
        );

        // Cursor 卸载 MCP server（stdin 关闭）之后才算断开。
        let (status, _, _) = node.close_and_wait();
        assert_eq!(status.code(), Some(0));
        await_bridge_connected(&wait, false, "MCP server 退出后 bridge 仍报已连接");
    }

    /// 调用方显式钉过的 sessionId 归它自己：既不能被并发对话抢走，用完也不能进空闲池
    /// 被下一个新对话捡去（那等于把两段无关对话并进同一个标签）。
    #[test]
    fn node_stdio_never_hands_an_explicit_session_to_another_conversation() {
        let Some(mut bridge) = NodeBridge::spawn("explicit-session") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "钉死的对话", "sessionId": "mcp-7-103" }
            }
        }));
        let mut writer = fake.take_writer();
        let pinned = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(wait_session_of(&pinned), "mcp-7-103");

        // 挂起期间来的新对话必须另开标签。
        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "并发的新对话" } }
        }));
        let parallel = recv_wait_requests(&fake, 1).remove(0);
        assert_ne!(wait_session_of(&parallel), "mcp-7-103");

        // 钉死的那条结束后，它的 sessionId 也不该被回收给别人。
        resolve_wait(
            &mut writer,
            pinned["payload"]["requestId"].as_str().expect("requestId"),
            "回复",
        );
        let response = bridge.recv_message();
        assert_eq!(response["id"], 1);
        assert!(
            !response["result"]["content"].as_array().unwrap().iter().any(|block|
                block["text"].as_str().unwrap_or("").starts_with("[linger] This wait was auto-bound")),
            "显式指定 sessionId 的调用不该再回带绑定提示: {response}"
        );

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "后来的对话" } }
        }));
        let later = recv_wait_requests(&fake, 1).remove(0);
        assert_ne!(
            wait_session_of(&later),
            "mcp-7-103",
            "显式会话不进空闲池: {later}"
        );
    }

    /// 用户在桌面上贴的图要变成 MCP 的 `image` 内容块，模型才看得见。整条链路
    /// （submit_reply_payload → resolve 帧 → 工具结果）本来就带着 images，最后一步只塞进
    /// structuredContent 等于白传——那不是多模态输入通道。data URL 也要拆成裸 base64。
    #[test]
    fn user_images_come_back_as_mcp_image_content_blocks() {
        for (client, delivery_notice) in [("cursor", false), ("chatgpt", true)] {
        let Some(mut bridge) = NodeBridge::spawn_with_env(&format!("reply-images-{client}"), &[
            ("LINGER_CLIENT_ENGINE", if delivery_notice { "chatgpt".into() } else { String::new() }),
        ]) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);
        bridge.send_line(&json!({"jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"clientInfo":{"name":client}}}));
        let initialized = bridge.recv_message();
        assert!(initialized.get("error").is_none(), "{initialized}");

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "看看这张图", "sessionId": "s-img" }
            }
        }));

        let mut writer = fake.take_writer();
        let wait = recv_wait_requests(&fake, 1).remove(0);
        let returned_session = wait_session_of(&wait);
        let request_id = wait["payload"]["requestId"].as_str().expect("requestId");

        writeln!(
            writer,
            "{}",
            json!({
                "type": "resolve",
                "requestId": request_id,
                "payload": {
                    "text": "这是截图",
                    "images": [
                        { "data": "QUJD", "mimeType": "image/png" },
                        { "data": "data:image/jpeg;base64,REVG" },
                        { "mimeType": "image/gif" }
                    ]
                }
            })
        )
        .unwrap();
        writer.flush().unwrap();

        let response = bridge.recv_message();
        assert!(response.get("error").is_none(), "{response}");
        let content = &response["result"]["content"];
        assert_eq!(content[0]["text"], "这是截图");
        assert_eq!(content[1]["type"], "image", "图片没进内容块: {content}");
        assert_eq!(content[1]["data"], "QUJD");
        assert_eq!(content[1]["mimeType"], "image/png");
        // data URL 要拆成裸 base64 + mimeType，原样塞进去模型解不开。
        assert_eq!(content[2]["data"], "REVG");
        assert_eq!(content[2]["mimeType"], "image/jpeg");
        // Invalid image data is skipped. The supplied s-img is not a valid
        // session id, so the bind notice is required for every client. Only
        // ChatGPT receives the extra client-specific delivery directive.
        let bind_notice = format!(
            "[linger] This wait was auto-bound to Linger tab sessionId \"{returned_session}\". Pass sessionId: \"{returned_session}\" on every later wait_for_user_input call of this conversation, otherwise a parallel Cursor chat may take the tab over and the replies get mixed up."
        );
        assert_eq!(&content.as_array().unwrap()[..4], json!([
            { "type": "text", "text": "这是截图" },
            { "type": "image", "data": "QUJD", "mimeType": "image/png" },
            { "type": "image", "data": "REVG", "mimeType": "image/jpeg" },
            { "type": "text", "text": bind_notice }
        ]).as_array().unwrap().as_slice(), "one user text, two valid images, and the exact auto-bind notice are required");
        assert_eq!(content.as_array().unwrap().len(), if delivery_notice { 5 } else { 4 });
        if delivery_notice {
            let delivery = content[4]["text"].as_str().expect("delivery notice");
            assert!(delivery.starts_with("[linger delivery]"));
            assert!(delivery.contains(&returned_session));
        }
        }
    }

    /// 装上会话补丁后 Cursor 会把 `lingerComposerId` 注进出参 —— 那是「这条调用属于哪个
    /// 对话」的权威身份；`args.sessionId` 只是 agent 照上一次回复抄回来的号。抄来的号
    /// **不能**盖过权威身份：否则装补丁前已经学到 `mcp-<pid>-<n>` 的对话，在 Cursor 重启
    /// （pid 变了）后还在回传旧号，就不会绑回自己的 composer，而是凭空多出一个孤儿标签。
    #[test]
    fn composer_identity_outranks_an_echoed_session_id() {
        let Some(mut bridge) = NodeBridge::spawn("composer-outranks-session") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": {
                    "message": "问题",
                    "sessionId": "mcp-99999-1",
                    "lingerComposerId": "composer-abc"
                }
            }
        }));

        let wait = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(
            wait_session_of(&wait),
            "composer-abc",
            "补丁给的 composerId 必须压过 agent 回传的 sessionId: {wait}"
        );
        assert_eq!(wait["payload"]["composerId"], "composer-abc");
    }

    /// agent 回传的 UUID sessionId 不是钉死身份：没有 lingerComposerId 时必须新铸号，
    /// 否则第一次绑错之后会一直钉在别人的标签上，watch 也不跑。
    #[test]
    fn an_echoed_uuid_session_id_does_not_pin() {
        let Some(mut bridge) = NodeBridge::spawn("echoed-uuid-does-not-pin") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": {
                    "message": "问题",
                    "sessionId": "58c53b3b-aaaa-bbbb-cccc-dddddddddddd"
                }
            }
        }));

        let wait = recv_wait_requests(&fake, 1).remove(0);
        let session = wait_session_of(&wait);
        assert!(
            session.starts_with("mcp-") && session != "58c53b3b-aaaa-bbbb-cccc-dddddddddddd",
            "只有 UUID sessionId 必须铸号，不得落在该 UUID: {wait}"
        );
        assert_eq!(
            wait["payload"]["sessionAuto"], true,
            "铸号必须标 sessionAuto，否则 watch 不跑: {wait}"
        );
    }

    #[test]
    fn an_echoed_minted_session_id_is_reused() {
        let Some(mut bridge) = NodeBridge::spawn("echoed-minted-reused") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": {
                    "message": "问题",
                    "sessionId": "mcp-12-3"
                }
            }
        }));

        let wait = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(
            wait_session_of(&wait),
            "mcp-12-3",
            "铸号回传仍用这个号: {wait}"
        );
        assert_eq!(wait["payload"]["sessionAuto"], false, "{wait}");
    }

    #[test]
    fn linger_composer_id_outranks_an_echoed_uuid() {
        let Some(mut bridge) = NodeBridge::spawn("linger-outranks-uuid") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": {
                    "message": "问题",
                    "sessionId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                    "lingerComposerId": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"
                }
            }
        }));

        let wait = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(
            wait_session_of(&wait),
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
            "lingerComposerId 仍压过回传的 UUID: {wait}"
        );
    }

    /// `bridgeHello.cwd` 是桌面判断「当前工作区」「规则装没装」的依据，所以必须是 Cursor
    /// 打开的那个工作区。用户级 `~/.cursor/mcp.json` 起的 stdio 进程，`process.cwd()` 是
    /// Cursor 目录或用户目录，跟工作区无关 —— 真正的工作区在 `WORKSPACE_FOLDER_PATHS` 里。
    #[test]
    fn bridge_hello_reports_the_cursor_workspace_not_the_process_cwd() {
        let workspace = std::env::temp_dir().join(format!(
            "linger-fake-workspace-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&workspace).expect("mkdir fake workspace");

        let spawned = NodeBridge::spawn_with_env(
            "workspace-folder-paths",
            &[("WORKSPACE_FOLDER_PATHS", path_string(&workspace))],
        );
        let Some(mut bridge) = spawned else {
            let _ = fs::remove_dir_all(&workspace);
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": { "message": "问题" } }
        }));

        let hello = fake.recv_frame();
        assert_eq!(hello["type"], "bridgeHello");
        assert_eq!(
            hello["payload"]["cwd"],
            path_string(&workspace),
            "上报的应是 Cursor 的工作区，而不是进程 cwd: {hello}"
        );
        assert_ne!(hello["payload"]["cwd"], path_string(&bridge.dir));

        let _ = fs::remove_dir_all(&workspace);
    }

    /// 端口文件的发现顺序是「显式覆盖 → `~/.cursor` 规范位置 → cwd」。cwd 必须排最后：
    /// 工作区根目录里躺着一个残留的 `.linger-port`（旧实例没清 / 测试产物被拷进来）时，
    /// 旧顺序会让 MCP 一直去连一个没人监听的端口，还报成「bridge 不可达 / app 未启动」。
    #[test]
    fn port_file_override_beats_a_stale_port_in_the_cwd() {
        let port_dir = std::env::temp_dir().join(format!(
            "linger-port-precedence-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&port_dir).expect("mkdir port dir");
        let port_file = port_dir.join("linger-bridge.port");

        let spawned = NodeBridge::spawn_with_env(
            "port-file-precedence",
            &[("LINGER_BRIDGE_PORT_FILE", path_string(&port_file))],
        );
        let Some(bridge) = spawned else {
            let _ = fs::remove_dir_all(&port_dir);
            return;
        };

        // cwd 里的残留端口指向死端口：先读它就永远连不上。
        fs::write(bridge.dir.join(".linger-port"), "1").expect("write stale cwd port");

        let wait = crate::wait::WaitState::default();
        let _server = crate::bridge::start_with_port_file(wait.clone(), port_file.clone(), None)
            .expect("start real bridge");

        await_bridge_connected(
            &wait,
            true,
            "MCP 没按覆盖路径找到 bridge——多半又回头去读 cwd 里的残留端口了",
        );

        drop(bridge);
        let _ = fs::remove_dir_all(&port_dir);
    }

    /// Task 5 契约：`notifications/cancelled` 要打断在途 wait —— 向 app 发 `waitCancel`
    /// 撤掉队列，并且**不给被取消的请求回任何响应**（规范硬性要求）。
    #[test]
    fn node_stdio_cancels_pending_tool_call_without_responding() {
        let Some(mut bridge) = NodeBridge::spawn("cancel-pending") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "waiting to be cancelled", "sessionId": "mcp-7-104" }
            }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        let request_id = wait["payload"]["requestId"]
            .as_str()
            .expect("waitRequest 应带 requestId")
            .to_string();

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 7, "reason": "user aborted" }
        }));

        let cancel = fake.recv_frame();
        assert_eq!(
            cancel["type"], "waitCancel",
            "取消应通知 app 撤队列: {cancel}"
        );
        assert_eq!(cancel["payload"]["requestId"], request_id);
        assert_eq!(cancel["payload"]["sessionId"], "mcp-7-104");

        // 被取消的请求不回响应：下一条 stdout 必须是后发的 ping，而不是 id=7。
        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 8, "method": "ping" }));
        let next = bridge.recv_message();
        assert_eq!(next["id"], 8, "被取消的请求不该有响应: {next}");

        let (status, extra_stdout, stderr_text) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0));
        assert!(
            extra_stdout.is_empty(),
            "被取消的请求出现了迟到响应: {extra_stdout:?}"
        );
        assert!(
            stderr_text.contains("cancel request 7"),
            "取消应记 stderr: {stderr_text:?}"
        );
    }

    /// Cursor 点停止时 requestId 经常是字符串 `"7"`，tools/call 的 id 却是数字 7。
    /// 对不上就等于没取消，wait 一直挂着。
    #[test]
    fn node_stdio_cancels_when_request_id_is_stringified() {
        let Some(mut bridge) = NodeBridge::spawn("cancel-string-id") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "string id cancel", "sessionId": "s-str" }
            }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        assert_eq!(fake.recv_frame()["type"], "waitRequest");

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "7", "reason": "user aborted" }
        }));

        let cancel = fake.recv_frame();
        assert_eq!(
            cancel["type"], "waitCancel",
            "字符串 requestId 也该取消: {cancel}"
        );

        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 8, "method": "ping" }));
        let next = bridge.recv_message();
        assert_eq!(next["id"], 8, "被取消的请求不该有响应: {next}");
        let (status, extra_stdout, stderr_text) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0));
        assert!(extra_stdout.is_empty(), "迟到响应: {extra_stdout:?}");
        assert!(
            stderr_text.contains("cancel request"),
            "应记取消日志: {stderr_text:?}"
        );
    }

    /// app 发来的 waitCancel 不分「静默」与否：一律以 `isError` 结束那次 tools/call（与
    /// `node_stdio_wait_cancel_with_reason_still_returns_is_error` 同一条路），`silent` 标记被忽略。
    ///
    /// 2026-09-06 拍板维持现状：曾设想「静默撤销不回应」让模型别把工具失败当续跑信号，但两端都没
    /// 实现过这个语义，且 MCP 规范要求每个请求都有响应；不回应会让 Cursor 那侧的调用悬着。
    /// 这条用例守的是：响应恰好一条、带 isError、不多不少，ping 照常排在后面。
    #[test]
    fn node_stdio_silent_flag_on_wait_cancel_is_ignored_and_still_returns_is_error() {
        let Some(mut bridge) = NodeBridge::spawn("silent-wait-cancel") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "about to be silenced", "sessionId": "s-silent" }
            }
        }));

        let mut writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        let request_id = wait["payload"]["requestId"]
            .as_str()
            .expect("waitRequest 应带 requestId")
            .to_string();

        writeln!(
            writer,
            "{}",
            json!({
                "type": "waitCancel",
                "requestId": request_id,
                "payload": {
                    "requestId": request_id,
                    "sessionId": "s-silent",
                    "silent": true
                }
            })
        )
        .unwrap();
        writer.flush().unwrap();

        // 第一条 stdout：被撤销的 tools/call 以 isError 收尾，正文说明是 app 撤的。
        let cancelled = bridge.recv_message();
        assert_eq!(cancelled["id"], 7, "撤销应先回那次 tools/call: {cancelled}");
        assert_eq!(cancelled["result"]["isError"], true, "{cancelled}");
        let text = cancelled["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.contains("canceled by app"), "{cancelled}");

        // 之后的请求照常处理，且不再有第二条关于 id 7 的响应。
        bridge.send_line(&json!({ "jsonrpc": "2.0", "id": 8, "method": "ping" }));
        let next = bridge.recv_message();
        assert_eq!(next["id"], 8, "ping 应紧跟其后: {next}");
        assert!(next.get("result").is_some(), "{next}");

        let (status, extra_stdout, _) = bridge.close_and_wait();
        assert_eq!(status.code(), Some(0));
        assert!(
            extra_stdout.is_empty(),
            "撤销只能回一次，出现了迟到响应: {extra_stdout:?}"
        );
    }

    /// 带 reason 的 waitCancel（跨项目拒收等）仍要回 isError，模型才知道怎么改。
    #[test]
    fn node_stdio_wait_cancel_with_reason_still_returns_is_error() {
        let Some(mut bridge) = NodeBridge::spawn("reason-wait-cancel") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "wrong project", "sessionId": "s-refuse" }
            }
        }));

        let mut writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        let request_id = wait["payload"]["requestId"]
            .as_str()
            .expect("waitRequest 应带 requestId")
            .to_string();

        writeln!(
            writer,
            "{}",
            json!({
                "type": "waitCancel",
                "requestId": request_id,
                "payload": {
                    "requestId": request_id,
                    "sessionId": "s-refuse",
                    "reason": "这个 sessionId 属于另一个项目"
                }
            })
        )
        .unwrap();
        writer.flush().unwrap();

        let response = bridge.recv_message();
        assert_eq!(response["id"], 7, "{response}");
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            text.contains("另一个项目"),
            "isError 应带上拒收原因: {text}"
        );
    }

    /// Task 6 契约：客户端给了 `_meta.progressToken` 才上报进度，且 progress 单调递增、
    /// 回显同一个 token、带上 total。
    #[test]
    fn node_stdio_emits_progress_notifications_when_client_sends_token() {
        let Some(mut bridge) = NodeBridge::spawn("progress-with-token") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "slow human", "progressTotalMs": 5000 },
                "_meta": { "progressToken": "tok-1" }
            }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        assert_eq!(fake.recv_frame()["type"], "waitRequest");

        let first = bridge.recv_message();
        assert_eq!(first["method"], "notifications/progress", "{first}");
        assert!(first.get("id").is_none(), "进度是通知，不能带 id: {first}");
        assert_eq!(first["params"]["progressToken"], "tok-1");
        assert_eq!(first["params"]["total"], 5000);
        let first_progress = first["params"]["progress"]
            .as_f64()
            .expect("progress 应是数字");
        assert!(first_progress > 0.0, "progress 应为已等待毫秒: {first}");

        let second = bridge.recv_message();
        assert_eq!(second["method"], "notifications/progress");
        let second_progress = second["params"]["progress"]
            .as_f64()
            .expect("progress 应是数字");
        assert!(
            second_progress > first_progress,
            "progress 必须单调递增: {first_progress} -> {second_progress}"
        );
    }

    /// Task 6 契约：客户端没给 progressToken 时一条进度都不许发。
    #[test]
    fn node_stdio_sends_no_progress_without_token() {
        let Some(mut bridge) = NodeBridge::spawn("progress-without-token") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "no token", "progressTotalMs": 5000 }
            }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        assert_eq!(fake.recv_frame()["type"], "waitRequest");

        // 进度间隔 1s：2.5s 静默足以证明没在发。
        bridge.expect_silence(Duration::from_millis(2500));
    }

    /// Task 7 契约：`deadlineMs` 到点即收尾 —— 回 isError 结果（文案含 deadline）
    /// 并给 app 发 `waitCancel` 清掉队列里的僵尸 wait。
    #[test]
    fn node_stdio_deadline_expiry_returns_is_error_and_cancels_wait() {
        let Some(mut bridge) = NodeBridge::spawn("deadline-expiry") else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "wait_for_user_input",
                "arguments": { "message": "expires fast", "deadlineMs": 300 }
            }
        }));
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        assert_eq!(wait["payload"]["deadlineMs"], 300);

        let cancel = fake.recv_frame();
        assert_eq!(cancel["type"], "waitCancel", "超时也要撤队列: {cancel}");

        let response = bridge.recv_message();
        assert_eq!(response["id"], 13);
        assert!(
            response.get("error").is_none(),
            "超时属执行失败，不该回 JSON-RPC error: {response}"
        );
        assert_eq!(response["result"]["isError"], true, "{response}");
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.contains("deadline"), "isError 文案应点明超时: {text}");
    }

    /// 漂移断言：归还前缀、Cursor 上限、lease 余量三处常量钉在脚本里，规则文件与工具描述都按
    /// 它们写。改了任一处，这里先红。
    #[test]
    fn node_script_pins_the_renewal_contract_constants() {
        assert!(SCRIPT_CONTENT.contains("const RENEW_SIGNAL = \"__TIMEOUT_RENEW__\";"));
        assert!(SCRIPT_CONTENT.contains("const CLIENT_CALL_CEILING_MS = 60 * 60_000;"));
        assert!(SCRIPT_CONTENT.contains(
            "const CALL_LEASE_MS = envDurationMs(\"LINGER_CALL_LEASE_MS\", CLIENT_CALL_CEILING_MS - 5 * 60_000);"
        ));
        assert!(SCRIPT_CONTENT.contains(
            "const RENEW_GRACE_MS = envDurationMs(\"LINGER_RENEW_GRACE_MS\", 5 * 60_000);"
        ));
        // 工具描述是模型最可靠的通道（Cursor 每次都把它塞进上下文），契约得写在那里。
        assert!(SCRIPT_CONTENT.contains("Keep-alive: Cursor caps a single tool call at 60 minutes"));
    }

    /// 把 lease / grace 缩到亚秒，测「Cursor 60 分钟上限之前主动归还、模型再调即原地接回」这条链。
    fn spawn_renewing_bridge(label: &str, lease_ms: u64, grace_ms: u64) -> Option<NodeBridge> {
        NodeBridge::spawn_with_env(
            label,
            &[
                ("LINGER_CALL_LEASE_MS", lease_ms.to_string()),
                ("LINGER_RENEW_GRACE_MS", grace_ms.to_string()),
            ],
        )
    }

    fn wait_call(id: i64, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": "wait_for_user_input", "arguments": arguments }
        })
    }

    #[test]
    fn node_chatgpt_two_followups_keep_delivering_answers_and_rearm_the_wait() {
        let Some(mut bridge) = NodeBridge::spawn_with_env(
            "chatgpt-two-followups", &[("LINGER_CLIENT_ENGINE", "chatgpt".into())],
        ) else { return; };
        let fake = FakeBridge::start(&bridge.dir);
        bridge.send_line(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"clientInfo":{"name":"codex"}}}));
        let init = bridge.recv_message();
        assert!(init["result"]["instructions"].as_str().unwrap().contains("NEW answer"));
        for round in 0..2 {
            let answer = format!("assistant answer {round}");
            bridge.send_line(&wait_call(2 + round, json!({
                "message": answer, "sessionId": "mcp-7-200"
            })));
            let mut writer = fake.take_writer();
            let request = recv_wait_requests(&fake, 1).remove(0);
            assert_eq!(request["payload"]["sessionId"], "mcp-7-200");
            assert_eq!(request["payload"]["message"], answer);
            let reply = format!("user follow-up {round}");
            resolve_wait(&mut writer, request["payload"]["requestId"].as_str().unwrap(), &reply);
            let result = bridge.recv_message();
            assert_eq!(result["result"]["content"][0]["text"], reply);
            assert_eq!(result["result"]["structuredContent"]["sessionId"], "mcp-7-200");
            let hint = result["result"]["content"].as_array().unwrap().last().unwrap()["text"].as_str().unwrap();
            assert!(hint.contains("complete NEW answer"));
            assert!(hint.contains("mcp-7-200"));
        }
        // The answer to the second follow-up is delivered AND leaves a live wait.
        bridge.send_line(&wait_call(4, json!({"message":"assistant answer 2","sessionId":"mcp-7-200"})));
        let pending = recv_wait_requests(&fake, 1).remove(0);
        assert_eq!(pending["payload"]["message"], "assistant answer 2");
        bridge.send_line(&json!({"jsonrpc":"2.0","id":5,"method":"ping"}));
        assert_eq!(bridge.recv_message()["id"], 5);
    }

    /// 本轮要修的那件事：Cursor 给每次 tools/call 封 60 分钟，到点只在本地 reject、不通知 server，
    /// 模型于是把上一条回答原样再发一遍，桌面与手机每小时多一条同文气泡。
    ///
    /// 桥接现在在上限之前**主动归还**（正常结果、文本以 `__TIMEOUT_RENEW__` 开头、不是 isError），
    /// 模型按提示同参再调，桥接把新调用接回**同一条 socket**：app 只收到一帧 `waitRenew`，
    /// 没有新连接、没有第二条 `waitRequest`——也就不会有第二条气泡 / toast / 推送。
    #[test]
    fn node_stdio_hands_the_call_back_before_the_client_ceiling_and_reattaches_silently() {
        let Some(mut bridge) = spawn_renewing_bridge("renew-reattach", 400, 5_000) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        let args = json!({ "message": "还在等你", "sessionId": "mcp-7-105" });
        bridge.send_line(&wait_call(2, args.clone()));
        let mut writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let wait = fake.recv_frame();
        assert_eq!(wait["type"], "waitRequest");
        let request_id = wait["payload"]["requestId"]
            .as_str()
            .expect("waitRequest 应带 requestId")
            .to_string();

        // lease 到点：调用以正常结果归还。
        let handback = bridge.recv_message();
        assert_eq!(handback["id"], 2);
        assert!(handback.get("error").is_none(), "{handback}");
        let result = &handback["result"];
        assert!(
            result.get("isError").is_none(),
            "归还不是错误，模型看到 isError 会当成失败: {result}"
        );
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert!(
            text.starts_with("__TIMEOUT_RENEW__"),
            "归还文本要以约定前缀开头: {text}"
        );
        assert!(
            text.contains("exactly the same arguments"),
            "要明确让模型同参再调: {text}"
        );
        assert!(
            text.contains("mcp-7-105"),
            "钉了号就把号写进去，模型才知道传哪个: {text}"
        );
        assert_eq!(result["structuredContent"]["renew"], true);
        assert_eq!(result["structuredContent"]["renewCount"], 1);
        assert_eq!(result["structuredContent"]["requestId"], request_id);
        assert_eq!(result["structuredContent"]["text"], "__TIMEOUT_RENEW__");

        // 归还之后 app 那边什么都不该收到：等待还挂着。
        assert!(fake.frames.try_recv().is_err(), "归还不该给 app 发任何帧");

        // 模型同参再调：接回同一条 link。
        bridge.send_line(&wait_call(3, args));
        let renew = fake.recv_frame();
        assert_eq!(
            renew["type"], "waitRenew",
            "接回只该给 app 一帧 waitRenew: {renew}"
        );
        assert_eq!(
            renew["payload"]["requestId"], request_id,
            "必须是原来那条等待的 requestId"
        );
        assert_eq!(renew["payload"]["sessionId"], "mcp-7-105");
        assert_eq!(renew["payload"]["renewCount"], 1);
        assert_eq!(renew["payload"]["message"], "还在等你");
        assert!(
            fake.writers
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "接回不该新开连接，否则 app 会把它当成新等待再出一条气泡"
        );

        // app 在**原 socket** 上回复，新调用拿到。
        resolve_wait(&mut writer, &request_id, "这是回复");
        let response = bridge.recv_message();
        assert_eq!(response["id"], 3, "回复要落到接回的那次调用上: {response}");
        assert!(response["result"].get("isError").is_none(), "{response}");
        assert_eq!(response["result"]["content"][0]["text"], "这是回复");
        assert_eq!(
            response["result"]["structuredContent"]["requestId"],
            request_id
        );
    }

    /// 归还与接回之间用户正好回了话：回复 park 在桥接里，模型一回来就拿到，不丢。
    /// （旧实现里这种回复投给一个 Cursor 早已丢弃的请求，被静默吞掉。）
    #[test]
    fn node_stdio_parks_a_reply_that_lands_between_handback_and_reattach() {
        let Some(mut bridge) = spawn_renewing_bridge("renew-parked", 300, 5_000) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        let args = json!({ "message": "窄缝", "sessionId": "s-gap" });
        bridge.send_line(&wait_call(2, args.clone()));
        let mut writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let request_id = fake.recv_frame()["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        let handback = bridge.recv_message();
        assert_eq!(
            handback["result"]["structuredContent"]["renew"], true,
            "{handback}"
        );

        // 模型还没回来，用户先回了。
        resolve_wait(&mut writer, &request_id, "趁空回的");
        bridge.expect_silence(Duration::from_millis(200));

        bridge.send_line(&wait_call(3, args));
        let response = bridge.recv_message();
        assert_eq!(response["id"], 3);
        assert_eq!(
            response["result"]["content"][0]["text"], "趁空回的",
            "窄缝里的回复必须交给接回的调用: {response}"
        );
        assert!(
            fake.frames.try_recv().is_err(),
            "已经有终局的 link 接回时不该再给 app 发帧"
        );
    }

    /// 归还后模型一直没回来（被用户停掉 / Cursor 出状况）：宽限到点撤掉 app 侧的等待，
    /// 别让侧栏钉在「等待回复」。
    #[test]
    fn node_stdio_cancels_the_wait_when_nobody_reattaches_within_grace() {
        let Some(mut bridge) = spawn_renewing_bridge("renew-grace", 300, 500) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&wait_call(
            2,
            json!({ "message": "没人回来", "sessionId": "s-lost" }),
        ));
        let _writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let request_id = fake.recv_frame()["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        assert_eq!(
            bridge.recv_message()["result"]["structuredContent"]["renew"],
            true
        );

        let cancel = fake.recv_frame();
        assert_eq!(cancel["type"], "waitCancel", "宽限过了要撤队列: {cancel}");
        assert_eq!(cancel["payload"]["requestId"], request_id);
        // 没有调用挂着，撤销无人可交，stdout 不该冒出任何东西。
        bridge.expect_silence(Duration::from_millis(300));
    }

    /// 没钉号的调用只能按原文认接回：同文再调 → 接回；换了一句话 → 当新等待（新连接、新 waitRequest），
    /// 绝不冒认。归还文本里也不给临时号，免得模型拿它去钉。
    #[test]
    fn node_stdio_matches_an_unpinned_renewal_by_message() {
        let Some(mut bridge) = spawn_renewing_bridge("renew-by-text", 300, 5_000) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        bridge.send_line(&wait_call(2, json!({ "message": "没钉号的问题" })));
        let mut first_writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let first = fake.recv_frame();
        assert_eq!(first["payload"]["sessionAuto"], true);
        let first_id = first["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();

        let handback = bridge.recv_message();
        let text = handback["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.starts_with("__TIMEOUT_RENEW__"), "{text}");
        assert!(
            !text.contains("sessionId"),
            "未钉号的归还不该报临时号: {text}"
        );

        bridge.send_line(&wait_call(3, json!({ "message": "没钉号的问题" })));
        let renew = fake.recv_frame();
        assert_eq!(renew["type"], "waitRenew", "同文再调应按原文接回: {renew}");
        assert_eq!(renew["payload"]["requestId"], first_id);

        // 另一句话：不是接回，是新等待。
        bridge.send_line(&wait_call(4, json!({ "message": "另一句话" })));
        let mut second_writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let second = fake.recv_frame();
        assert_eq!(
            second["type"], "waitRequest",
            "换了措辞就该是新 waitRequest: {second}"
        );
        assert_eq!(second["payload"]["message"], "另一句话");
        let second_id = second["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        assert_ne!(second_id, first_id);

        resolve_wait(&mut first_writer, &first_id, "给第一条的");
        let r3 = bridge.recv_message();
        assert_eq!(r3["id"], 3);
        assert_eq!(r3["result"]["content"][0]["text"], "给第一条的");
        resolve_wait(&mut second_writer, &second_id, "给第二条的");
        let r4 = bridge.recv_message();
        assert_eq!(r4["id"], 4);
        assert_eq!(r4["result"]["content"][0]["text"], "给第二条的");
    }

    /// 端到端（真 node 脚本 + 真 bridge + 真等待队列）：归还 → 同参再调 → 接回，app 侧看到的
    /// 是**同一条**等待（requestId、入队时刻不变、队列恒 1）、♻ 计数 +1；随后用户回复照常
    /// 落到接回的那次调用上。这正是「不再出第二条气泡」在 app 数据面上的样子。
    #[test]
    fn a_renewed_call_keeps_one_queued_wait_and_bumps_renew_count() {
        let Some(mut node) = spawn_renewing_bridge("e2e-renew", 400, 5_000) else {
            return;
        };
        let wait = crate::wait::WaitState::default();
        let _server =
            crate::bridge::start_with_port_file(wait.clone(), node.dir.join(".linger-port"), None)
                .expect("start real bridge");

        let mut args = json!({ "message": "检查已完成", "sessionId": "mcp-29001-1", "followups": [] });
        node.send_line(&wait_call(1, args.clone()));
        let sessions = await_sessions(&wait, 1);
        assert_eq!(sessions, vec!["mcp-29001-1".to_string()]);
        let before = wait.snapshot(Some("mcp-29001-1"));
        let request_id = before["front"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        let enqueued_at = before["front"]["enqueuedAt"].as_i64().expect("enqueuedAt");
        assert_eq!(before["front"]["renewCount"], 0);
        assert_eq!(before["front"]["followups"], json!([]));

        // lease 到点归还；app 这边的等待原地不动。
        let handback = node.recv_message();
        assert_eq!(handback["id"], 1);
        assert_eq!(
            handback["result"]["structuredContent"]["renew"], true,
            "{handback}"
        );
        assert_eq!(
            wait.snapshot(Some("mcp-29001-1"))["queueLength"],
            1,
            "归还不撤等待"
        );

        // 同一句续接时补交推荐，沿用同一条等待。
        args["followups"] = json!([" 检查测试报告 ", "对照修复前后的结果"]);
        node.send_line(&wait_call(2, args));
        let deadline = Instant::now() + Duration::from_secs(10);
        let renewed = loop {
            let snap = wait.snapshot(Some("mcp-29001-1"));
            if snap["front"]["renewCount"] == 1 {
                break snap;
            }
            assert!(
                Instant::now() < deadline,
                "10s 内 app 没收到 waitRenew，快照: {snap}"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(renewed["queueLength"], 1, "接回不是新等待");
        assert_eq!(renewed["front"]["followups"], json!(["检查测试报告", "对照修复前后的结果"]));
        assert_eq!(
            renewed["front"]["requestId"], request_id,
            "requestId 不变，前端不会当成新回复"
        );
        assert_eq!(
            renewed["front"]["enqueuedAt"], enqueued_at,
            "等待计时不归零"
        );
        assert_eq!(renewed["sessionMeta"]["renewCount"], 1);
        assert_eq!(
            renewed["sessionRuntimeStatuses"]["mcp-29001-1"]["status"],
            "waitingUser"
        );

        // 用户此时回复：落到接回的那次调用（id 2）。
        assert!(wait
            .resolve_front("mcp-29001-1", "拍板了".into(), Vec::new())
            .is_some());
        let response = node.recv_message();
        assert_eq!(response["id"], 2, "{response}");
        assert_eq!(response["result"]["content"][0]["text"], "拍板了");
        assert_eq!(wait.snapshot(Some("mcp-29001-1"))["queueLength"], 0);
    }

    /// 接回之后用户在 Cursor 点停止（`notifications/cancelled` 带的是**新**请求 id）：
    /// 整条 link 结束——app 收到 waitCancel，被取消的请求按规范不回响应。
    #[test]
    fn node_stdio_client_cancel_after_reattach_ends_the_link() {
        let Some(mut bridge) = spawn_renewing_bridge("renew-client-cancel", 300, 5_000) else {
            return;
        };
        let fake = FakeBridge::start(&bridge.dir);

        let args = json!({ "message": "接回后点停止", "sessionId": "s-stop" });
        bridge.send_line(&wait_call(2, args.clone()));
        let _writer = fake.take_writer();
        assert_eq!(fake.recv_frame()["type"], "bridgeHello");
        let request_id = fake.recv_frame()["payload"]["requestId"]
            .as_str()
            .expect("requestId")
            .to_string();
        assert_eq!(bridge.recv_message()["id"], 2);

        bridge.send_line(&wait_call(3, args));
        assert_eq!(fake.recv_frame()["type"], "waitRenew");

        bridge.send_line(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 3, "reason": "user stopped" }
        }));
        let cancel = fake.recv_frame();
        assert_eq!(
            cancel["type"], "waitCancel",
            "点停止要撤掉 app 侧等待: {cancel}"
        );
        assert_eq!(cancel["payload"]["requestId"], request_id);
        bridge.expect_silence(Duration::from_millis(300));
    }
}
