//! Google Antigravity 桌面客户端（Antigravity 2.0）适配。
//!
//! 控制与闭环方式：
//! 1. 会话与项目归属：直接读取 `%USERPROFILE%/.gemini/antigravity/conversation_summaries.db`
//!    解码 `workspace_uris`，获取本地权威路径，自动按权威工作区归组。
//! 2. 双模投递与等待闭环：
//!    - 首选 MCP 协议：`~/.gemini/config/mcp_config.json` 注入 `linger` stdio MCP 服务；
//!    - CDP 降级通道：读取 `DevToolsActivePort`，向 `div[contenteditable="true"]` 输入并派发。
//! 3. 中断控制：CDP 定位 `<button aria-label="Stop execution">` 触发点击并撤销等待。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

use crate::client_accounts::{antigravity as accounts, managed, Client};
use crate::store::Store;
use crate::wait::WaitState;
use super::{
    antigravity_delivery::{AcceptedTurn, PageInputWitness, RunObservation, RUN_OBSERVATION},
    antigravity_transcript as transcript,
};

pub const ANTIGRAVITY_SESSION_PREFIX: &str = "antigravity-";
pub const ANTIGRAVITY_PLATFORM: &str = "antigravity";
pub const DEFAULT_CDP_PORT: u16 = 53547;

static TEST_BLOCK_TRANSPORT: AtomicBool = AtomicBool::new(false);
static RELAUNCHING: AtomicBool = AtomicBool::new(false);
static WINDOW_SEND: std::sync::Mutex<()> = std::sync::Mutex::new(());
static APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();
pub fn attach(app: tauri::AppHandle) {
    if APP.set(app.clone()).is_ok() {
        if let Err(error) = std::thread::Builder::new()
            .name("antigravity-delivery-status".into())
            .spawn(move || watch_delivery_runs(app))
        {
            eprintln!("[antigravity] delivery status observer unavailable: {error}");
        }
    }
}


#[cfg(test)]
pub fn test_block_transport(on: bool) {
    TEST_BLOCK_TRANSPORT.store(on, Ordering::SeqCst);
}

fn transport_blocked() -> bool {
    TEST_BLOCK_TRANSPORT.load(Ordering::SeqCst)
}

pub fn is_antigravity_id(id: &str) -> bool {
    id.starts_with(ANTIGRAVITY_SESSION_PREFIX)
}

pub fn conversation_id_from_linger(linger_id: &str) -> Option<&str> {
    linger_id.strip_prefix(ANTIGRAVITY_SESSION_PREFIX)
}

pub fn linger_id_from_conversation(conv_id: &str) -> String {
    format!("{ANTIGRAVITY_SESSION_PREFIX}{conv_id}")
}

/// Percent-decode string（例如 `file:///c%3A/workspace` -> `file:///c:/workspace`）。
pub fn percent_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let mut chars = input.bytes().peekable();
    while let Some(b) = chars.next() {
        if b == b'%' {
            let h1 = chars.next();
            let h2 = chars.next();
            if let (Some(h1), Some(h2)) = (h1, h2) {
                let hex_str = format!("{}{}", h1 as char, h2 as char);
                if let Ok(val) = u8::from_str_radix(&hex_str, 16) {
                    bytes.push(val);
                    continue;
                }
                bytes.push(b'%');
                bytes.push(h1);
                bytes.push(h2);
                continue;
            }
            bytes.push(b'%');
            if let Some(h1) = h1 {
                bytes.push(h1);
            }
            continue;
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).to_string()
}

/// 将 `file:///c%3A/workspace/path` 转换为规范化本地路径。
pub fn local_path_from_uri(uri: &str) -> Option<String> {
    let decoded = percent_decode(uri.trim());
    let stripped = decoded
        .strip_prefix("file:///")
        .or_else(|| decoded.strip_prefix("file://"))?;

    let path = if stripped.len() >= 2 && stripped.as_bytes()[1] == b':' {
        crate::commands::workspace::normalize_path(Path::new(stripped))
    } else {
        #[cfg(windows)]
        {
            let s = stripped.strip_prefix('/').unwrap_or(stripped);
            crate::commands::workspace::normalize_path(Path::new(s))
        }
        #[cfg(not(windows))]
        {
            let full = if stripped.starts_with('/') {
                stripped.to_string()
            } else {
                format!("/{stripped}")
            };
            crate::commands::workspace::normalize_path(Path::new(&full))
        }
    };
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub fn devtools_port_file() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(app_data) = std::env::var("APPDATA") {
            let p = PathBuf::from(app_data).join("Antigravity").join("DevToolsActivePort");
            if p.exists() {
                return Some(p);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = home_dir() {
            let p = home
                .join("Library")
                .join("Application Support")
                .join("Antigravity")
                .join("DevToolsActivePort");
            if p.exists() {
                return Some(p);
            }
        }
    }
    home_dir().map(|h| {
        #[cfg(windows)]
        {
            h.join("AppData").join("Roaming").join("Antigravity").join("DevToolsActivePort")
        }
        #[cfg(target_os = "macos")]
        {
            h.join("Library").join("Application Support").join("Antigravity").join("DevToolsActivePort")
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            h.join(".config").join("Antigravity").join("DevToolsActivePort")
        }
    })
}

fn configured_cdp_port() -> Option<u16> {
    std::env::var("LINGER_ANTIGRAVITY_CDP_PORT").ok()
        .and_then(|port| port.trim().parse::<u16>().ok())
        .filter(|port| *port != 0)
}

pub fn read_devtools_port() -> Result<u16, String> {
    if let Some(port) = configured_cdp_port() { return Ok(port); }
    let Some(file) = devtools_port_file() else {
        return Err("找不到 Antigravity 数据目录".into());
    };
    if !file.exists() {
        return Err(format!("Antigravity DevToolsActivePort 不存在: {}", file.display()));
    }
    let content = fs::read_to_string(&file).map_err(|e| format!("读取 DevToolsActivePort 失败: {e}"))?;
    let first = content.lines().next().unwrap_or("").trim();
    first.parse::<u16>().ok().filter(|port| *port != 0)
        .ok_or_else(|| "Antigravity 尚未写入有效的调试端口".to_owned())
}

pub fn cdp_port() -> u16 {
    read_devtools_port().unwrap_or(DEFAULT_CDP_PORT)
}

pub fn port_open(port: u16) -> bool {
    TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .is_ok()
}

pub fn conversation_db_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".gemini").join("antigravity").join("conversation_summaries.db"))
}

pub fn transcript_path(conv_id: &str) -> Option<PathBuf> {
    home_dir().map(|h| {
        h.join(".gemini")
            .join("antigravity")
            .join("brain")
            .join(conv_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    })
}

fn arg_val(args: &Value, key: &str) -> Value {
    args.get(key).map(transcript_value).unwrap_or(Value::Null)
}

fn arg_str(args: &Value, key: &str) -> String {
    match arg_val(args, key) {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn short_path_label(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .trim()
        .split(['\\', '/'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    match parts.len() {
        0 => raw.trim().to_string(),
        1 => parts[0].to_string(),
        n => format!("{}/{}", parts[n - 2], parts[n - 1]),
    }
}

fn first_non_empty_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

fn clip_chars(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    match trimmed.char_indices().nth(max) {
        None => trimmed.to_string(),
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
    }
}

fn clean_user_input(raw: &str) -> Option<String> {
    let body = if let Some(start) = raw.find("<USER_REQUEST>") {
        let rest = &raw[start + "<USER_REQUEST>".len()..];
        rest.find("</USER_REQUEST>").map_or(rest, |end| &rest[..end])
    } else {
        raw.split("<ADDITIONAL_METADATA>").next().unwrap_or(raw)
    };
    let mut text = body.trim().to_string();
    if let Some(idx) = text.find("请用 read_file 打开下面的图片后再回答。") {
        let tail = &text[idx..];
        let only_images = tail
            .lines()
            .skip(1)
            .all(|line| {
                let l = line.trim();
                l.is_empty() || (l.starts_with("[Image #") && l.ends_with(']'))
            });
        if only_images {
            text.truncate(idx);
        }
    }
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

struct CleanedGeneric {
    output: String,
    exit_code: Option<i64>,
    task_id: Option<String>,
    background: bool,
}

fn clean_generic_output(raw: &str) -> CleanedGeneric {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized.lines().peekable();
    while let Some(line) = lines.peek() {
        let trimmed = line.trim();
        if trimmed.starts_with("Created At:") || trimmed.starts_with("Completed At:") {
            lines.next();
        } else {
            break;
        }
    }
    let rest: Vec<&str> = lines.collect();
    let joined = rest.join("\n");
    let mut exit_code = None;
    let mut task_id = None;
    let mut background = false;
    for line in &rest {
        let trimmed = line.trim();
        if let Some(code_str) = trimmed
            .strip_prefix("Command exited with code ")
            .and_then(|s| s.strip_suffix('.'))
        {
            exit_code = code_str.trim().parse::<i64>().ok();
        }
        if let Some(id) = trimmed.strip_prefix("Tool is running as a background task with task id:") {
            let id = id.trim();
            if !id.is_empty() {
                task_id = Some(id.to_string());
                background = true;
            }
        }
    }
    let output = if let Some(idx) = joined.find("Command output:\n") {
        joined[idx + "Command output:\n".len()..].trim().to_string()
    } else if let Some(idx) = joined.find("Log output:\n") {
        joined[idx + "Log output:\n".len()..].trim().to_string()
    } else {
        joined.trim().to_string()
    };
    CleanedGeneric {
        output,
        exit_code,
        task_id,
        background,
    }
}

fn build_edit_diff_preview(name: &str, args: &Value) -> Option<Value> {
    const MAX_DIFF_LINES: usize = 200;
    const MAX_LINE_CHARS: usize = 300;
    let mut lines = Vec::new();
    let mut truncated = false;
    let mut push_lines = |sign: &str, block: &str| {
        for line in block.replace("\r\n", "\n").lines() {
            if lines.len() >= MAX_DIFF_LINES {
                truncated = true;
                return;
            }
            lines.push(json!({"t": sign, "n": Value::Null, "s": clip_chars(line, MAX_LINE_CHARS)}));
        }
    };
    if name == "edit_file" {
        let edits = arg_val(args, "Edits");
        if let Some(arr) = edits.as_array() {
            for item in arr {
                let target = item.get("Target").and_then(Value::as_str).unwrap_or("");
                let replacement = item.get("Replacement").and_then(Value::as_str).unwrap_or("");
                if !target.is_empty() {
                    push_lines("-", target);
                }
                if !replacement.is_empty() {
                    push_lines("+", replacement);
                }
            }
        } else {
            let target = arg_str(args, "Target");
            let replacement = arg_str(args, "Replacement");
            if !target.is_empty() {
                push_lines("-", &target);
            }
            if !replacement.is_empty() {
                push_lines("+", &replacement);
            }
        }
    } else if name == "write_file" {
        let content = arg_str(args, "Content");
        if !content.is_empty() {
            push_lines("+", &content);
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(json!({ "kind": "diff", "lines": lines, "truncated": truncated }))
}

fn parse_system_notification(
    raw: &str,
    task_summaries: &HashMap<String, String>,
) -> Option<(String, String, String)> {
    let body = raw
        .find("<SYSTEM_MESSAGE>")
        .map(|i| {
            let rest = &raw[i + "<SYSTEM_MESSAGE>".len()..];
            rest.find("</SYSTEM_MESSAGE>").map_or(rest, |e| &rest[..e])
        })
        .unwrap_or(raw)
        .trim();
    let content_idx = body.find("content=")?;
    let header = &body[..content_idx];
    let content = body[content_idx + "content=".len()..].trim();
    let sender = header
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("sender="))
        .unwrap_or("");
    let task_label = task_summaries
        .get(sender)
        .cloned()
        .or_else(|| sender.rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_string));

    if let Some(rest) = content.strip_prefix("Background command is still running after ") {
        let dur = rest.split(':').next().unwrap_or("").trim();
        let fallback_cmd = rest.split_once(':').map(|(_, c)| first_non_empty_line(c)).unwrap_or_default();
        let label = task_label
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clip_chars(&fallback_cmd, 72));
        let title = if label.is_empty() {
            format!("后台任务通知超时（已运行 {dur}）")
        } else if dur.is_empty() {
            format!("{label}：通知超时")
        } else {
            format!("{label}：通知超时（已运行 {dur}）")
        };
        return Some(("timeout".into(), title, content.to_string()));
    }
    if content.contains("finished with result:") {
        let label = task_label.unwrap_or_else(|| "后台任务".into());
        return Some((
            "finished".into(),
            format!("{label}：后台任务已完成"),
            content.to_string(),
        ));
    }
    None
}

enum PendingToolKind {
    Hidden,
    Tool {
        bubble_idx: usize,
        name: String,
        summary: String,
    },
}

struct PendingBatch {
    planner_step: i64,
    entries: Vec<PendingToolKind>,
    next_cursor: usize,
}

fn transcript_bubbles(content: &str) -> Vec<Value> {
    let lines = content.lines().collect::<Vec<_>>();
    let records: Vec<Value> = lines
        .iter()
        .skip(lines.len().saturating_sub(400))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let total = records.len();
    let mut bubbles = Vec::<Value>::new();
    let mut pending: Option<PendingBatch> = None;
    let mut task_summaries = HashMap::<String, String>::new();
    let mut active_focus: Option<String> = None;

    let settle_pending = |pending: &mut Option<PendingBatch>, bubbles: &mut [Value]| {
        if let Some(batch) = pending.take() {
            for entry in batch.entries {
                if let PendingToolKind::Tool { bubble_idx, .. } = entry {
                    if bubbles[bubble_idx]["tool"]["status"] == "running" {
                        bubbles[bubble_idx]["tool"]["status"] = json!("completed");
                    }
                }
            }
        }
    };

    for (rec_idx, record) in records.iter().enumerate() {
        let is_last_record = rec_idx + 1 == total;
        let step = record["step_index"].as_i64().unwrap_or(rec_idx as i64);
        let at = record["created_at"].as_str().unwrap_or("");
        let rec_status = match record["status"].as_str() {
            Some("ERROR" | "FAILED") => "error",
            Some("DONE" | "COMPLETE") => "completed",
            _ => "running",
        };
        let rec_type = record["type"].as_str().unwrap_or("");

        if rec_type == "USER_INPUT" {
            settle_pending(&mut pending, &mut bubbles);
            active_focus = None;
            if let Some(body) = record["content"].as_str().and_then(clean_user_input) {
                bubbles.push(json!({
                    "bubbleId": format!("antigravity-{step:06}-0-user"),
                    "type": 1,
                    "text": body,
                    "thinking": "",
                    "live": false,
                    "createdAt": at,
                }));
            }
            continue;
        }

        if rec_type == "SYSTEM_MESSAGE" {
            if let Some(raw) = record["content"].as_str() {
                if let Some((kind, title, detail)) = parse_system_notification(raw, &task_summaries) {
                    bubbles.push(json!({
                        "bubbleId": format!("antigravity-{step:06}-5-notice"),
                        "type": 2,
                        "text": "",
                        "thinking": "",
                        "toolResult": detail,
                        "createdAt": at,
                        "tool": {
                            "name": "system_notice",
                            "status": "completed",
                            "arg": title,
                            "display": {
                                "type": "antigravity",
                                "activity": "notice",
                                "noticeKind": kind,
                                "title": title,
                            },
                            "preview": {
                                "kind": "markdown",
                                "text": detail,
                            },
                        }
                    }));
                }
            }
            continue;
        }

        if rec_type == "ERROR_MESSAGE" {
            settle_pending(&mut pending, &mut bubbles);
            if let Some(msg) = record["content"].as_str().filter(|s| !s.trim().is_empty()) {
                let title = clip_chars(&first_non_empty_line(msg), 120);
                bubbles.push(json!({
                    "bubbleId": format!("antigravity-{step:06}-5-error"),
                    "type": 2,
                    "text": "",
                    "thinking": "",
                    "toolResult": msg,
                    "createdAt": at,
                    "tool": {
                        "name": "error",
                        "status": "error",
                        "arg": title,
                        "display": {
                            "type": "antigravity",
                            "activity": "notice",
                            "noticeKind": "error",
                            "title": title,
                        },
                        "preview": {
                            "kind": "markdown",
                            "text": msg,
                        },
                    }
                }));
            }
            continue;
        }

        if rec_type == "PLANNER_RESPONSE" {
            settle_pending(&mut pending, &mut bubbles);
            let is_running = rec_status == "running" && is_last_record;
            if let Some(thinking) = record["thinking"].as_str().filter(|s| !s.trim().is_empty()) {
                bubbles.push(json!({
                    "bubbleId": format!("antigravity-{step:06}-1-think"),
                    "type": 2,
                    "text": "",
                    "thinking": thinking,
                    "live": is_running,
                    "createdAt": at,
                    "display": {
                        "type": "antigravity",
                        "activity": "think",
                    },
                }));
            }
            if let Some(calls) = record["tool_calls"].as_array() {
                let mut entries = Vec::with_capacity(calls.len());
                let initial_tool_status = if is_last_record { "running" } else { rec_status };
                for (index, call) in calls.iter().enumerate() {
                    let name = call["name"].as_str().unwrap_or("tool");
                    let args = &call["args"];
                    if name.ends_with("wait_for_user_input")
                        || (name == "call_mcp_tool"
                            && transcript_value(&args["ServerName"]) == "linger"
                            && transcript_value(&args["ToolName"]) == "wait_for_user_input")
                    {
                        entries.push(PendingToolKind::Hidden);
                        continue;
                    }
                    if name == "update_focus" {
                        let focus = arg_str(args, "focus").trim().to_string();
                        if !focus.is_empty() {
                            active_focus = Some(focus);
                        }
                        entries.push(PendingToolKind::Hidden);
                        continue;
                    }
                    if name == "update_steps" {
                        if let Some(arr) = arg_val(args, "steps").as_array() {
                            let normalized: Vec<Value> = arr
                                .iter()
                                .filter_map(|item| {
                                    let title = item.get("title").and_then(Value::as_str)?.trim();
                                    if title.is_empty() {
                                        return None;
                                    }
                                    let status = item
                                        .get("status")
                                        .and_then(Value::as_str)
                                        .unwrap_or("pending");
                                    Some(json!({ "title": title, "status": status }))
                                })
                                .collect();
                            if !normalized.is_empty() {
                                bubbles.push(json!({
                                    "bubbleId": format!("antigravity-{step:06}-3-steps-{index:02}"),
                                    "type": 2,
                                    "text": "",
                                    "thinking": "",
                                    "toolResult": "",
                                    "createdAt": at,
                                    "tool": {
                                        "name": "update_steps",
                                        "status": "completed",
                                        "arg": "",
                                        "display": {
                                            "type": "antigravity",
                                            "activity": "steps",
                                            "steps": normalized,
                                        },
                                        "preview": Value::Null,
                                    }
                                }));
                            }
                        }
                        entries.push(PendingToolKind::Hidden);
                        continue;
                    }

                    let (arg_label, mut display, preview, summary_hint) = match name {
                        "run_command" => {
                            let cmd = arg_str(args, "CommandLine");
                            let summary = arg_str(args, "toolSummary");
                            let label = if !summary.trim().is_empty() {
                                summary.trim().to_string()
                            } else {
                                first_non_empty_line(&cmd)
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "command",
                                "summary": summary.trim(),
                                "command": cmd,
                                "shell": "zsh",
                            });
                            let preview = if cmd.trim().is_empty() {
                                Value::Null
                            } else {
                                json!({ "kind": "term", "command": cmd, "output": "", "shell": "zsh" })
                            };
                            (label.clone(), display, preview, label)
                        }
                        "read_file" => {
                            let full_path = arg_str(args, "Path");
                            let short = short_path_label(&full_path);
                            let start_line = arg_str(args, "StartLine");
                            let end_line = arg_str(args, "EndLine");
                            let range = match (start_line.is_empty(), end_line.is_empty()) {
                                (false, false) => Some(format!("L{start_line}-{end_line}")),
                                (false, true) => Some(format!("L{start_line}+")),
                                _ => None,
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "explore",
                                "op": "read",
                                "path": short,
                                "fullPath": full_path,
                                "range": range,
                            });
                            (short.clone(), display, Value::Null, short)
                        }
                        "edit_file" | "write_file" => {
                            let full_path = arg_str(args, "Path");
                            let short = short_path_label(&full_path);
                            let op = if name == "edit_file" { "edit" } else { "write" };
                            let preview = build_edit_diff_preview(name, args).unwrap_or(Value::Null);
                            let display = json!({
                                "type": "antigravity",
                                "activity": "edit",
                                "op": op,
                                "path": short,
                                "fullPath": full_path,
                            });
                            (short.clone(), display, preview, short)
                        }
                        "manage_task" => {
                            let action = arg_str(args, "Action");
                            let task_id = arg_str(args, "TaskId");
                            let task_name = task_summaries
                                .get(&task_id)
                                .cloned()
                                .unwrap_or_else(|| {
                                    task_id
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or(&task_id)
                                        .to_string()
                                });
                            let summary = match action.as_str() {
                                "status" if !task_name.is_empty() => format!("检查后台任务：{task_name}"),
                                "kill" if !task_name.is_empty() => format!("停止后台任务：{task_name}"),
                                "list" => "查看后台任务列表".to_string(),
                                _ if !task_name.is_empty() => format!("{action} {task_name}"),
                                _ => action.clone(),
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "explore",
                                "op": "task",
                                "summary": summary,
                                "taskId": task_id,
                            });
                            (summary.clone(), display, Value::Null, summary)
                        }
                        "search_web" => {
                            let query = arg_str(args, "query");
                            let display = json!({
                                "type": "antigravity",
                                "activity": "search",
                                "query": query,
                            });
                            (query.clone(), display, Value::Null, query)
                        }
                        "webview_browser" => {
                            let intention = arg_str(args, "intention");
                            let display = json!({
                                "type": "antigravity",
                                "activity": "browser",
                                "summary": intention,
                            });
                            (intention.clone(), display, Value::Null, intention)
                        }
                        "invoke_subagent" | "send_message" => {
                            let role = arg_str(args, "Role");
                            let summary = if !role.is_empty() {
                                role
                            } else if name == "invoke_subagent" {
                                arg_str(args, "TypeName")
                            } else {
                                "发送子代理消息".to_string()
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "subagent",
                                "summary": summary,
                            });
                            (summary.clone(), display, Value::Null, summary)
                        }
                        "call_mcp_tool" => {
                            let server = arg_str(args, "ServerName");
                            let tool_name = arg_str(args, "ToolName");
                            let summary = if !server.is_empty() && !tool_name.is_empty() {
                                format!("{server} / {tool_name}")
                            } else {
                                tool_name
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "tool",
                                "summary": summary,
                                "toolName": name,
                            });
                            (summary.clone(), display, Value::Null, summary)
                        }
                        _ => {
                            let summary = arg_str(args, "toolSummary");
                            let label = if !summary.is_empty() {
                                summary
                            } else {
                                arg_str(args, "Prompt")
                            };
                            let display = json!({
                                "type": "antigravity",
                                "activity": "tool",
                                "summary": label,
                                "toolName": name,
                            });
                            (label.clone(), display, Value::Null, label)
                        }
                    };
                    if let Some(focus) = active_focus.as_deref() {
                        if let Some(obj) = display.as_object_mut() {
                            obj.insert("focus".into(), json!(focus));
                        }
                    }
                    let bubble_idx = bubbles.len();
                    bubbles.push(json!({
                        "bubbleId": format!("antigravity-{step:06}-2-tool-{index:02}"),
                        "type": 2,
                        "text": "",
                        "thinking": "",
                        "toolResult": "",
                        "createdAt": at,
                        "tool": {
                            "name": name,
                            "status": initial_tool_status,
                            "arg": arg_label,
                            "display": display,
                            "preview": preview,
                        }
                    }));
                    entries.push(PendingToolKind::Tool {
                        bubble_idx,
                        name: name.to_string(),
                        summary: summary_hint,
                    });
                }
                if !entries.is_empty() {
                    pending = Some(PendingBatch {
                        planner_step: step,
                        entries,
                        next_cursor: 0,
                    });
                }
            }
            if let Some(text) = record["content"].as_str().filter(|s| !s.trim().is_empty()) {
                bubbles.push(json!({
                    "bubbleId": format!("antigravity-{step:06}-4-text"),
                    "type": 2,
                    "text": text,
                    "thinking": "",
                    "live": is_running,
                    "createdAt": at,
                    "display": {
                        "type": "antigravity",
                        "activity": "text",
                    },
                }));
            }
            continue;
        }

        if rec_type == "GENERIC" {
            let raw_output = record["content"].as_str().unwrap_or("");
            let cleaned = clean_generic_output(raw_output);
            if let Some(batch) = pending.as_mut() {
                let target_idx = if step > batch.planner_step
                    && ((step - batch.planner_step - 1) as usize) < batch.entries.len()
                {
                    (step - batch.planner_step - 1) as usize
                } else {
                    batch.next_cursor
                };
                batch.next_cursor = (target_idx + 1).max(batch.next_cursor);
                if let Some(PendingToolKind::Tool {
                    bubble_idx,
                    name,
                    summary,
                }) = batch.entries.get(target_idx)
                {
                    if let Some(tid) = cleaned.task_id.as_ref() {
                        if !summary.trim().is_empty() {
                            task_summaries.insert(tid.clone(), summary.clone());
                        }
                    }
                    let effective_status = if rec_status == "error"
                        || cleaned.exit_code.is_some_and(|code| code != 0)
                    {
                        "error"
                    } else if rec_status == "running" {
                        if is_last_record {
                            "running"
                        } else {
                            "completed"
                        }
                    } else {
                        "completed"
                    };
                    let bubble = &mut bubbles[*bubble_idx];
                    bubble["toolResult"] = json!(cleaned.output);
                    bubble["tool"]["status"] = json!(effective_status);
                    if let Some(display) = bubble["tool"]["display"].as_object_mut() {
                        if let Some(code) = cleaned.exit_code {
                            display.insert("exitCode".into(), json!(code));
                        }
                        if cleaned.background {
                            display.insert("background".into(), json!(true));
                        }
                        if let Some(tid) = cleaned.task_id.as_ref() {
                            display.insert("taskId".into(), json!(tid));
                        }
                    }
                    if name == "run_command" {
                        let cmd = bubble["tool"]["display"]["command"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        bubble["tool"]["preview"] = json!({
                            "kind": "term",
                            "command": cmd,
                            "output": cleaned.output,
                            "shell": "zsh",
                            "exitCode": cleaned.exit_code,
                        });
                    } else if bubble["tool"]["preview"].is_null() && !cleaned.output.trim().is_empty() {
                        bubble["tool"]["preview"] = json!({
                            "kind": "markdown",
                            "text": clip_chars(&cleaned.output, 4000),
                        });
                    }
                }
            }
        }
    }
    bubbles
}

fn replay_path(mirror: &crate::mirror::MirrorRuntime, session_id: &str, path: &Path) {
    let Ok(mut file)=fs::File::open(path) else { return; };
    let Ok(meta)=file.metadata() else { return; };
    let start=meta.len().saturating_sub(4*1024*1024);
    if file.seek(SeekFrom::Start(start)).is_err() { return; }
    let mut bytes=Vec::new();
    if file.take(4*1024*1024).read_to_end(&mut bytes).is_err() { return; }
    let bubbles=transcript_bubbles(&String::from_utf8_lossy(&bytes));
    if !bubbles.is_empty() { mirror.ingest_stream(&json!({"composerId":session_id,"authoritative":true,"ts":crate::store::now_ms(),"bubbles":bubbles})); }
}

pub fn replay_into(mirror: &crate::mirror::MirrorRuntime, session_id: &str) {
    if let Some(path)=conversation_id_from_linger(session_id).and_then(transcript_path) { replay_path(mirror,session_id,&path); }
}

pub fn prepare_mirror(app: &tauri::AppHandle, mirror: &crate::mirror::MirrorRuntime, session_id: &str) {
    use tauri::Manager;
    use std::sync::Arc;
    static STARTED: AtomicBool=AtomicBool::new(false);
    mirror.register_external_source(session_id);
    if let Some(path)=bound_conversation(&app.state::<Store>(),session_id).as_deref().and_then(transcript_path) { replay_path(mirror,session_id,&path); }
    if STARTED.swap(true,Ordering::SeqCst) { return; }
    let app=app.clone();
    let spawned=std::thread::Builder::new().name("antigravity-mirror".into()).spawn(move || {
        let mut seen=std::collections::HashMap::new();
        loop {
            if let Some(mirror)=app.try_state::<Arc<crate::mirror::MirrorRuntime>>() {
                let subscribed=mirror.subscribed();
                seen.retain(|id,_| subscribed.contains(id));
                for id in subscribed.into_iter().filter(|id|crate::commands::session_is_antigravity(&app.state::<Store>(), id)) {
                    let Some(path)=bound_conversation(&app.state::<Store>(),&id).as_deref().and_then(transcript_path) else { continue; };
                    let Ok(meta)=fs::metadata(&path) else { continue; };
                    let stamp=(meta.len(),meta.modified().ok());
                    if seen.get(&id)==Some(&stamp) { continue; }
                    seen.insert(id.clone(),stamp);
                    replay_path(&mirror,&id,&path);
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    if spawned.is_err() { STARTED.store(false,Ordering::SeqCst); }
}

#[derive(Debug, Clone)]
pub struct AntigravitySummary {
    pub conversation_id: String,
    pub project_id: String,
    pub title: String,
    pub workspace: Option<String>,
    pub status: String,
    pub last_modified_time: String,
    pub not_fully_idle: bool,
}

pub fn list_summaries() -> Result<Vec<AntigravitySummary>, String> {
    let Some(db_path) = conversation_db_path() else {
        return Err("无法定位用户目录".into());
    };
    if !db_path.exists() {
        return Ok(Vec::new());
    }

    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("打开 conversation_summaries.db 失败: {e}"))?;

    let mut stmt = conn
        .prepare(
            "SELECT conversation_id, title, workspace_uris, status, last_modified_time, not_fully_idle, project_id \
             FROM conversation_summaries ORDER BY last_modified_time DESC",
        )
        .map_err(|e| format!("准备查询失败: {e}"))?;

    let rows = stmt
        .query_map([], |row| {
            let conv_id: String = row.get(0)?;
            let title: String = row.get(1)?;
            let uris_raw: String = row.get(2)?;
            let status: String = row.get(3)?;
            let last_mod: String = row.get(4)?;
            let not_idle_num: i64 = row.get(5).unwrap_or(0);
            let project_id:String=row.get(6).unwrap_or_default();
            Ok((conv_id, title, uris_raw, status, last_mod, not_idle_num != 0,project_id))
        })
        .map_err(|e| format!("执行查询失败: {e}"))?;

    let mut list = Vec::new();
    for row in rows.flatten() {
        let (conversation_id, title, uris_raw, status, last_modified_time, not_fully_idle,project_id) = row;
        let mut workspace = None;
        if let Ok(Value::Array(uris)) = serde_json::from_str::<Value>(&uris_raw) {
            for uri in uris {
                if let Some(uri_str) = uri.as_str() {
                    if let Some(local) = local_path_from_uri(uri_str) {
                        workspace = Some(local);
                        break;
                    }
                }
            }
        }
        list.push(AntigravitySummary {
            conversation_id,
            project_id,
            title,
            workspace,
            status,
            last_modified_time,
            not_fully_idle,
        });
    }

    Ok(list)
}

pub fn sync_sessions_to_store(store: &Store) -> Result<usize, String> {
    let summaries = list_summaries()?;
    reconcile_transcripts(store, &summaries)?;
    let mut count = 0;
    for s in &summaries {
        let linger_id = bound_linger_session(store, &s.conversation_id).unwrap_or_else(|| linger_id_from_conversation(&s.conversation_id));
        let _ = store.op_upsert_empty_session(&linger_id);
        if let Some(ref ws) = s.workspace {
            let _ = store.op_restamp_workspace(&linger_id, ws);
        }
        let _ = store.mutate_sessions(|data| {
            if let Some(item) = data.sessions.iter_mut().find(|i| i.id == linger_id) {
                item.extra.insert("platform".into(), json!(ANTIGRAVITY_PLATFORM));
                item.extra.entry("preferredMode").or_insert(json!("default"));
                item.extra.entry("preferredModel").or_insert(json!(""));
                item.extra.entry("preferredEffort").or_insert(json!(""));
            }
        });
        count += 1;
    }
    let _ = sync_summary_titles(store, &summaries);
    Ok(count)
}

fn strip_legacy_image_read_note(body: &str) -> &str {
    const NOTE: &str = "请用 read_file 打开下面的图片后再回答。";
    let trimmed = body.trim();
    if trimmed.starts_with(NOTE) {
        return "";
    }
    trimmed
        .split_once(&format!("\n\n{NOTE}"))
        .map_or(trimmed, |(before, _)| before.trim())
}

fn is_placeholder_antigravity_title(session: &crate::store::Session) -> bool {
    let title = session.title.trim();
    if title.is_empty() || title == session.id || title == "Antigravity" || title == "新会话" {
        return true;
    }
    session
        .workspace
        .as_deref()
        .and_then(|ws| Path::new(ws).file_name().and_then(|s| s.to_str()))
        .is_some_and(|folder| folder == title)
}

fn summary_title_can_replace(session: &crate::store::Session) -> bool {
    session.title.trim().is_empty() || session.title == session.id || session.title_provisional
}

fn sync_summary_titles(store: &Store, summaries: &[AntigravitySummary]) -> Result<usize, String> {
    let mut titles_by_conv: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for summary in summaries {
        let title = summary.title.trim();
        if !title.is_empty() {
            titles_by_conv
                .entry(summary.conversation_id.as_str())
                .or_insert(title);
        }
    }
    store.mutate_sessions_if_dirty(|data| {
        let mut owner_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for row in &data.sessions {
            if !(is_antigravity_id(&row.id)
                || row.extra.get("platform").and_then(Value::as_str) == Some(ANTIGRAVITY_PLATFORM))
            {
                continue;
            }
            let conv = row
                .extra
                .get("antigravityConversationId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .or_else(|| conversation_id_from_linger(&row.id));
            if let Some(conv) = conv {
                *owner_counts.entry(conv.to_owned()).or_insert(0) += 1;
            }
        }
        let mut changed = 0usize;
        for row in &mut data.sessions {
            if !(is_antigravity_id(&row.id)
                || row.extra.get("platform").and_then(Value::as_str) == Some(ANTIGRAVITY_PLATFORM))
            {
                continue;
            }
            if !summary_title_can_replace(row) {
                continue;
            }
            let conv = row
                .extra
                .get("antigravityConversationId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .or_else(|| conversation_id_from_linger(&row.id))
                .map(str::to_owned);
            let summary_title = conv.as_deref().and_then(|conv| {
                (owner_counts.get(conv).copied() == Some(1))
                    .then(|| titles_by_conv.get(conv).copied())
                    .flatten()
            });
            if let Some(title) = summary_title {
                if row.title != title || !row.title_provisional {
                    row.title = title.to_owned();
                    row.title_provisional = true;
                    changed += 1;
                }
            } else if is_placeholder_antigravity_title(row) {
                let opening = row.messages.iter().find(|m| m.role == "user").map(|first| {
                    let source = first.workflow_title_source();
                    let raw = source.as_deref().unwrap_or(first.body.as_str());
                    crate::mobile::strip_compose_wait_hint(&crate::wait::plain_user_text(
                        strip_legacy_image_read_note(raw),
                    ))
                });
                if let Some(plain) = opening.filter(|s| !s.trim().is_empty()) {
                    let title = crate::mobile::compose_title(&plain);
                    if row.title != title || !row.title_provisional {
                        row.title = title;
                        row.title_provisional = true;
                        changed += 1;
                    }
                }
            }
        }
        (changed, changed > 0)
    })
}

fn transcript_value(value: &Value) -> Value {
    value.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| value.clone())
}

fn wait_arguments(call: &Value) -> Option<Value> {
    let raw = &call["args"];
    match call["name"].as_str()? {
        "call_mcp_tool" if transcript_value(&raw["ServerName"]) == "linger"
            && transcript_value(&raw["ToolName"]) == "wait_for_user_input" => Some(transcript_value(&raw["Arguments"])),
        "mcp__linger__wait_for_user_input" | "mcp_linger_wait_for_user_input" => Some(transcript_value(raw)),
        _ => None,
    }
}

fn wait_call_matches(call: &Value, id: &str, message: &str) -> bool {
    if message.is_empty() { return false; }
    let Some(args) = wait_arguments(call) else { return false; };
    if args.is_object() {
        return args["message"].as_str() == Some(message)
            && args["sessionId"].as_str().filter(|s| !s.is_empty()).map_or(true, |s| s == id);
    }
    // Native transcripts truncate string arguments, sometimes in the middle of
    // a JSON escape. Compare the encoded message prefix, never execute/rewrite
    // it or match arbitrary diagnostic text. Callers also require a unique owner.
    let Some(raw) = args.as_str() else { return false; };
    let Some((prefix, suffix)) = raw.rsplit_once("\n<truncated ") else { return false; };
    if !suffix.ends_with(" bytes>") || !suffix.trim_end_matches(" bytes>").bytes().all(|b| b.is_ascii_digit()) { return false; }
    let mut rest = prefix.trim_start().strip_prefix('{').unwrap_or("").trim_start();
    while !rest.is_empty() {
        let mut key = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let Some(Ok(key_name)) = key.next() else { return false; };
        rest = rest[key.byte_offset()..].trim_start();
        let Some(value) = rest.strip_prefix(':') else { return false; };
        rest = value.trim_start();
        let mut value = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        match value.next() {
            Some(Ok(value_json)) => {
                if key_name == "sessionId" && value_json.as_str().is_some_and(|s| !s.is_empty() && s != id) { return false; }
                rest = rest[value.byte_offset()..].trim_start();
                let Some(next) = rest.strip_prefix(',') else { return false; };
                rest = next.trim_start();
            }
            _ if key_name == "message" && rest.len() >= 256 => {
                return serde_json::to_string(message).is_ok_and(|encoded| encoded.starts_with(rest));
            }
            _ => return false,
        }
    }
    false
}

fn read_transcript_tail(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(4 * 1024 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(4 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn reconcile_transcripts(store: &Store, summaries: &[AntigravitySummary]) -> Result<usize, String> {
    let candidates = store.read(|data| data.sessions.sessions.iter()
        .filter(|s| crate::cursor_identity::looks_minted(&s.id)
            && s.extra.get("platform").and_then(Value::as_str) == Some(ANTIGRAVITY_PLATFORM)
            && !s.extra.contains_key("antigravityConversationId"))
        .filter_map(|s| s.messages.iter().rev().find(|m| m.role == "assistant")
            .map(|m| (s.id.clone(), m.body.clone())))
        .collect::<Vec<_>>());
    if candidates.is_empty() { return Ok(0); }
    let logs = summaries.iter().filter_map(|s| {
        Some((s, read_transcript_tail(&transcript_path(&s.conversation_id)?)?))
    }).collect::<Vec<_>>();
    reconcile_evidence(store, &candidates, &logs)
}

fn reconcile_evidence(store: &Store, candidates: &[(String, String)], logs: &[(&AntigravitySummary, String)]) -> Result<usize, String> {
    let mut bindings = Vec::new();
    for (id, message) in candidates {
        let owners = logs.iter().filter(|(_, text)| text.lines().any(|line| {
            serde_json::from_str::<Value>(line).ok().is_some_and(|record|
                record["type"] == "PLANNER_RESPONSE" && record["tool_calls"].as_array().is_some_and(|calls|
                    calls.iter().any(|call| wait_call_matches(call, id, message))))
        })).map(|(summary, _)| *summary).collect::<Vec<_>>();
        if let [owner] = owners.as_slice() {
            if let Some(cwd) = owner.workspace.as_deref() {
                bindings.push((id.clone(), owner.conversation_id.clone(), cwd.to_owned()));
            }
        }
    }
    store.mutate_sessions_if_dirty(|data| {
        let mut changed = 0;
        for (id, conversation, cwd) in bindings {
            if let Some(row) = data.sessions.iter_mut().find(|s| s.id == id) {
                if row.workspace_is_authoritative() && row.workspace.as_deref().is_some_and(|ws| !crate::commands::same_workspace(ws, &cwd)) { continue; }
                row.extra.insert("antigravityConversationId".into(), json!(conversation));
                row.workspace = Some(cwd);
                row.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
                changed += 1;
            }
        }
        (changed, changed > 0)
    })
}

pub fn spawn(app: tauri::AppHandle) {
    use tauri::Manager;
    let _ = std::thread::Builder::new().name("antigravity-projects".into()).spawn(move || loop {
        let store = app.state::<Store>();
        if let Ok(summaries) = list_summaries() {
            let mut changed = reconcile_transcripts(&store, &summaries).unwrap_or(0) > 0;
            changed |= sync_summary_titles(&store, &summaries).unwrap_or(0) > 0;
            if changed { crate::bridge::request_state_push(); }
        }
        let wait = app.state::<WaitState>();
        let mut legacy_replying = false;
        for (id, _) in wait.replying_targets().into_iter().filter(|(id, _)| crate::commands::session_is_antigravity(&store, id)) {
            match managed::session_profile(&store, Client::Antigravity, &id) {
                Ok(Some(profile)) => {
                    if let Some(thread) = bound_conversation(&store, &id) {
                        if let Ok(port) = accounts::port(profile.directory.as_deref()) {
                            if let Ok(page) = native_page_at(port, Some(&thread)) {
                                let snapshot = ui_call_on_with_timeout(&page.ws_url, "status", &json!(profile.identity.key), Some(Duration::from_secs(2)));
                                if snapshot.is_ok_and(|snapshot| snapshot["threadId"] == thread && snapshot["busy"] == true) {
                                    wait.note_running(&id, true, crate::store::now_ms());
                                }
                            }
                        }
                    }
                }
                Ok(None) => legacy_replying = true,
                Err(_) => {}
            }
        }
        if legacy_replying {
            if let Ok(snapshots) = runtime_snapshots() {
                let now = crate::store::now_ms();
                for snapshot in snapshots {
                    confirm_runtime_snapshot(&store, &wait, &snapshot, now);
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

fn runtime_snapshots() -> Result<Vec<Value>, String> {
    if transport_blocked() { return Err("Antigravity 传输已关闭".into()); }
    let port = cdp_port();
    if !port_open(port) { return Err("Antigravity 桌面端未连接".into()); }
    let targets = super::grok_bot_cdp::list_page_targets(port)?;
    let ui = desktop_ui();
    let expression = format!("(() => {{ try {{ return ({ui}).status(); }} catch (_) {{ return null; }} }})()");
    // A different open window may be running the bound thread. Read every
    // native conversation page without changing its focus or navigation.
    Ok(targets.iter().filter(|page| native_page_url(&page.url).is_some_and(|url| url.path().starts_with("/c/")))
        .filter_map(|page| super::grok_bot_cdp::eval_ws(&page.ws_url, &expression).ok())
        .collect())
}

fn confirm_runtime_snapshot(store: &Store, wait: &WaitState, snapshot: &Value, now: i64) {
    if snapshot["busy"] != true { return; }
    let Some(thread) = snapshot["threadId"].as_str().filter(|id|
        super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id)) else { return; };
    let candidates = store.read(|data| data.sessions.sessions.iter().filter(|session|
        (is_antigravity_id(&session.id) || session.extra.get("platform").and_then(Value::as_str) == Some(ANTIGRAVITY_PLATFORM))
            && !session.extra.contains_key(managed::SESSION_ACCOUNT)
            && (session.extra.get("antigravityConversationId").and_then(Value::as_str) == Some(thread)
                || (session.id == linger_id_from_conversation(thread)
                    && !session.extra.get("antigravityConversationId").and_then(Value::as_str).is_some_and(|bound| bound != thread)))
    ).map(|session| session.id.clone()).collect::<Vec<_>>());
    if let [id] = candidates.as_slice() {
        // Unknown/offscreen/idle is not a terminal event. Only the exact live
        // thread can renew an already running turn; stopped turns stay stopped.
        wait.note_running(id, true, now);
    }
}

/// Only the latest planner's typed Linger call is identity evidence. User text,
/// diagnostic commands and older turns mentioning the same answer are ignored.
fn transcript_wait_matches(text: &str, request: &crate::wait::WaitRequest) -> bool {
    if request.message.is_empty() { return false; }
    for line in text.lines().rev() {
        let Ok(record) = serde_json::from_str::<Value>(line) else { continue; };
        match record["type"].as_str() {
            Some("USER_INPUT") => return false,
            Some("PLANNER_RESPONSE") => {
                return record["tool_calls"].as_array().is_some_and(|calls| calls.iter().any(|call| {
                    wait_call_matches(call, &request.session_id, &request.message)
                        || wait_arguments(call).is_some_and(|args| {
                            args["renewalId"].as_str()
                                .and_then(|id| id.rsplit_once(':'))
                                .is_some_and(|(id, count)| id == request.request_id
                                    && count.parse::<u32>().is_ok_and(|count| count > 0))
                        })
                }));
            }
            _ => {}
        }
    }
    false
}

pub(crate) fn wait_owner(store: &Store, request: &crate::wait::WaitRequest) -> Option<(String, String)> {
    if crate::commands::session_is_antigravity(store, &request.session_id)
        && bound_conversation(store, &request.session_id).is_some()
        && store.session_workspace_is_authoritative(&request.session_id) {
        return Some((request.session_id.clone(), store.session_workspace(&request.session_id)?));
    }
    let summaries = list_summaries().ok()?;
    let mut owners = Vec::new();
    for summary in summaries.into_iter().take(128) {
        // Stopped conversations retain their final tool call in transcript.jsonl.
        // Repeated answers must only match a currently running conversation.
        if !summary.not_fully_idle && !summary.status.ends_with("_RUNNING") { continue; }
        let id = bound_linger_session(store, &summary.conversation_id).unwrap_or_else(|| linger_id_from_conversation(&summary.conversation_id));
        if !crate::cursor_identity::looks_minted(&request.session_id) && request.session_id != id { continue; }
        let Some(path) = transcript_path(&summary.conversation_id) else { continue; };
        let Ok(mut file) = fs::File::open(&path) else { continue; };
        let Ok(meta) = file.metadata() else { continue; };
        let start = meta.len().saturating_sub(1024 * 1024);
        if file.seek(SeekFrom::Start(start)).is_err() { continue; }
        let mut bytes = Vec::new();
        if file.take(1024 * 1024).read_to_end(&mut bytes).is_err() { continue; }
        if !transcript_wait_matches(&String::from_utf8_lossy(&bytes), request) { continue; }
        let Some(cwd) = summary.workspace else { continue; };
        if let crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) = crate::commands::workspace::claim_from_grok_cli_cwd(&cwd) {
            owners.push((id, cwd));
        }
    }
    if owners.len() == 1 { owners.pop() } else { None }
}

pub fn eval_page(port: u16, expression: &str) -> Result<Value, String> {
    let targets = super::grok_bot_cdp::list_page_targets(port)?;
    let page = select_send_page(&targets, None)
        .ok_or_else(|| "Antigravity CDP 调试端口上未找到活动页面，请先打开主窗口".to_string())?;
    super::grok_bot_cdp::eval_ws(&page.ws_url, expression)
}

pub(crate) const STOP_UNKNOWN: &str = "Antigravity 停止结果待核对";

pub(crate) fn is_stop_session(session_id: &str) -> bool {
    use tauri::Manager;
    is_antigravity_id(session_id)
        || APP.get().is_some_and(|app| {
            let store = app.state::<Store>();
            crate::commands::session_is_antigravity(&store, session_id)
                && (stop_pilot() || stop_attempt(&store, session_id).is_some_and(|attempt| !attempt.settled))
        })
}

pub(crate) fn stop_pilot() -> bool {
    std::env::var_os("LINGER_ANTIGRAVITY_CONFIRMED_STOP").is_some_and(|value| value == "1")
}

pub fn stop(wait: &WaitState, session_id: &str, target: Option<&str>) -> Result<Value, String> {
    use tauri::Manager;
    if !stop_pilot() {
        if let Some(app) = APP.get() {
            let store = app.state::<Store>();
            if let Some(previous) = stop_attempt(&store, session_id).filter(|stop| !stop.settled) {
                if target.is_some_and(|target| target != previous.target) {
                    return Err(stop_unknown());
                }
                return stop_confirmed(&store, wait, session_id, Some(&previous.target), None, false);
            }
        }
        return stop_legacy(APP.get().map(|app| app.state::<Store>()).as_deref(), wait, session_id);
    }
    let app = APP.get().ok_or_else(|| STOP_UNKNOWN.to_owned())?;
    let target = target.ok_or_else(stop_unknown)?;
    stop_confirmed(&app.state::<Store>(), wait, session_id, Some(target), None, true)
}

pub(crate) fn stop_workflow(
    store: &Store,
    wait: &WaitState,
    session: &str,
    delivery_id: &str,
    dispatch: &str,
    request_seq: Option<u64>,
) -> Result<Value, String> {
    if stop_pilot() {
        let turn = workflow_turn(store, session, delivery_id, dispatch).ok_or_else(stop_unknown)?;
        return stop_confirmed(store, wait, session, None, Some((dispatch, &turn, request_seq)), true);
    }
    if let Some(previous) = stop_attempt(store, session).filter(|stop| !stop.settled) {
        if previous.dispatch.as_deref() == Some(dispatch)
            || previous.dispatch.is_none() && workflow_turn(store, session, delivery_id, dispatch)
                .is_some_and(|turn| turn.thread == previous.thread && turn.cursor == previous.cursor)
        {
            return stop_confirmed(store, wait, session, Some(&previous.target), None, false);
        }
    }
    stop_legacy(Some(store), wait, session)
}

fn stop_unknown() -> String {
    format!("{STOP_UNKNOWN}，请在原对话查看当前回合")
}

const STOP_ATTEMPT: &str = "antigravityStopAttempt";
const STOP_RUN: &str = "antigravityStopRun";
const PENDING_STOP_RUN: &str = "antigravityPendingStopRun";
const MCP_STOP_RUN: &str = "antigravityMcpStopRun";
const PENDING_MCP_STOP_RUN: &str = "antigravityPendingMcpStopRun";
const WORKFLOW_TURN: &str = "antigravityWorkflowTurn";

#[derive(serde::Deserialize, serde::Serialize)]
struct WorkflowTurn {
    dispatch: String,
    delivery: String,
    thread: String,
    account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_input: Option<transcript::NativeInputIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log_input: Option<transcript::LoggedInput>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verified_mcp_input: bool,
    origin: WorkflowTurnOrigin,
}

#[derive(serde::Deserialize, serde::Serialize)]
enum WorkflowTurnOrigin {
    Desktop {
        before: Option<transcript::Cursor>,
        body: String,
        input: Option<transcript::Cursor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        witness: Option<PageInputWitness>,
        #[serde(default)]
        unsent: bool,
    },
    Mcp {
        input: transcript::Cursor,
        before: transcript::Cursor,
        request: String,
        #[serde(default = "mcp_consumed_default")]
        consumed: bool,
    },
}

fn mcp_consumed_default() -> bool { true }

fn read_workflow_turn_record(store: &Store, session: &str) -> Option<(Value, WorkflowTurn)> {
    store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        let value = row.extra.get(WORKFLOW_TURN)?.clone();
        let turn = serde_json::from_value(value.clone()).ok()?;
        Some((value, turn))
    })
}

fn read_workflow_turn(store: &Store, session: &str) -> Option<WorkflowTurn> {
    read_workflow_turn_record(store, session).map(|(_, turn)| turn)
}

fn saved_workflow_turn(store: &Store, session: &str, delivery: &str, dispatch: &str) -> Option<WorkflowTurn> {
    read_workflow_turn(store, session).filter(|turn| turn.dispatch == dispatch && turn.delivery == delivery)
}

pub(crate) fn workflow_turn(
    store: &Store, session: &str, delivery: &str, dispatch: &str,
) -> Option<AcceptedTurn> {
    if let Some(turn) = super::antigravity_delivery::accepted_workflow_turn(store, session, delivery, dispatch) {
        let valid = turn.continued_after.as_ref().is_none_or(|checkpoint| {
            transcript_path(&turn.thread).is_some_and(|path| transcript::checked(&path, checkpoint))
        });
        return valid.then_some(turn);
    }
    let (original, mut evidence) = read_workflow_turn_record(store, session)?;
    if evidence.delivery != delivery || evidence.dispatch != dispatch
        || bound_conversation(store, session).as_deref() != Some(&evidence.thread)
    {
        return None;
    }
    let path = transcript_path(&evidence.thread)?;
    if matches!(evidence.origin, WorkflowTurnOrigin::Desktop { input: None, unsent: false, .. }) {
        let _window = WINDOW_SEND.try_lock().ok()?;
        recover_desktop_workflow_turn(store, session, &original, &mut evidence)?;
    }
    let (cursor, continued_after) = match &evidence.origin {
        WorkflowTurnOrigin::Desktop { input: Some(input), unsent: false, .. } if transcript::checked(&path, input) => {
            (input.clone(), None)
        }
        WorkflowTurnOrigin::Desktop { .. } => return None,
        WorkflowTurnOrigin::Mcp { input, before, consumed, .. } => {
            if !*consumed || !transcript::checked(&path, before) {
                return None;
            }
            (input.clone(), Some(before.clone()))
        }
    };
    Some(AcceptedTurn { thread: evidence.thread, cursor, account: Some(evidence.account),
        stop_token: evidence.stop_token, page_input: evidence.page_input, log_input: evidence.log_input,
        verified_mcp_input: evidence.verified_mcp_input, continued_after })
}

pub(crate) fn has_workflow_turn(store: &Store, session: &str, delivery: &str, dispatch: &str) -> bool {
    saved_workflow_turn(store, session, delivery, dispatch).is_some()
}

pub(crate) fn has_unconfirmed_mcp_turn(store: &Store, session: &str, delivery: &str, dispatch: &str) -> bool {
    saved_workflow_turn(store, session, delivery, dispatch)
        .is_some_and(|turn| matches!(turn.origin, WorkflowTurnOrigin::Mcp { consumed: false, .. }))
}

pub(crate) fn recover_workflow_mcp(
    store: &Store, wait: &WaitState, session: &str, delivery: &str, dispatch: &str, prompt: &str,
    verify: impl FnOnce(&AcceptedTurn) -> bool,
) -> Result<bool, String> {
    use super::antigravity_delivery as ledger;
    if ledger::exists(store, session, delivery) {
        return ledger::recover_workflow_mcp(store, wait, session, delivery, dispatch, prompt, verify);
    }
    let Ok(_window) = WINDOW_SEND.try_lock() else { return Ok(false); };
    let Some(mut turn) = saved_workflow_turn(store, session, delivery, dispatch) else { return Ok(false); };
    let original = json!(turn);
    let WorkflowTurnOrigin::Mcp { input, before, request, consumed } = &mut turn.origin else {
        return Ok(false);
    };
    if *consumed || request.is_empty() || !verify(&AcceptedTurn {
        thread: turn.thread.clone(), cursor: input.clone(),
        account: Some(turn.account.clone()), stop_token: turn.stop_token.clone(), page_input: turn.page_input.clone(),
        log_input: turn.log_input.clone(), verified_mcp_input: turn.verified_mcp_input,
        continued_after: Some(before.clone()),
    }) {
        return Ok(false);
    }
    wait.retire_consumed_wait(session, request);
    *consumed = true;
    let accepted = json!(turn);
    let sent_at = crate::workflows::runtime::original_send_start(store, session, dispatch)
        .unwrap_or_else(crate::store::now_ms);
    let mut message = crate::store::Message {
        id: crate::store::gen_id("m"),
        role: "user".into(),
        ts: sent_at,
        body: crate::wait::markdown_body_with_images(prompt, &[]),
        extra: Default::default(),
    };
    message.extra.insert("workflowDispatchId".into(), json!(dispatch));
    let cap = store.read(|data| data.settings.max_messages as usize);
    let updated = store.commit_session_metadata(
        |data| {
            data.sessions.iter().position(|row| row.id == session
                && row.extra.get(WORKFLOW_TURN) == Some(&original)
                && row.extra.get("antigravityConversationId").and_then(Value::as_str)
                    .or_else(|| conversation_id_from_linger(&row.id)) == Some(turn.thread.as_str()))
        },
        |data, index| {
            let row = &mut data.sessions[*index];
            row.extra.insert(WORKFLOW_TURN.into(), accepted.clone());
            let recorded = row.messages.iter().any(|message| message.role == "user"
                && message.extra.get("workflowDispatchId").and_then(Value::as_str) == Some(dispatch));
            if !recorded {
                let index = row.messages.iter().position(|message| message.ts >= sent_at).unwrap_or(row.messages.len());
                row.messages.insert(index, message.clone());
                crate::store::apply_opening_title_from_send(row, prompt);
                if cap > 0 && row.messages.len() > cap {
                    row.messages.drain(..row.messages.len() - cap);
                }
            }
        },
    )?.is_some();
    if updated {
        crate::bridge::request_state_push();
    }
    Ok(updated)
}

fn capture_mcp_turn(store: &Store, session: &str) -> Option<AcceptedTurn> {
    let thread = bound_conversation(store, session)?;
    let path = transcript_path(&thread)?;
    let profile = managed::session_profile(store, Client::Antigravity, session).ok()?;
    let port = accounts::port(profile.as_ref().and_then(|profile| profile.directory.as_deref())).ok()?;
    let page = exact_page(port, &thread).ok()?;
    let account = ui_call_on_with_timeout(
        &page.ws_url, "accountIdentity", &Value::Null, Some(Duration::from_secs(2)),
    ).ok()?;
    if let Some(profile) = &profile {
        accounts::verify(profile, &account).ok()?;
    }
    let key = account["key"].as_str().filter(|key| !key.is_empty())?;
    let before = transcript::checkpoint(&path).ok()?;
    let native = transcript::latest_turn(&path).ok()?;
    let log_input = native.reread_logged_input(&path, &thread).ok()?;
    let page_input = if stop_pilot() {
        let recorded = ordinary_native_run(store, session, &thread, &path, &native.cursor);
        let expected = stop_page_input(&native, &thread, recorded.as_ref().and_then(AcceptedTurn::stop_page_input))?;
        let captured = capture_stop_page(&page, &thread, &path, &native, Some(key), &expected)?;
        if !matches_stop_account(recorded.as_ref(), &captured.account) || !log_input.matches(&captured.native_input) {
            return None;
        }
        Some(captured.native_input)
    } else {
        None
    };
    if transcript::checkpoint(&path).ok()? != before {
        return None;
    }
    Some(AcceptedTurn {
        thread, cursor: native.cursor.clone(), account: Some(transcript::digest(key.as_bytes())),
        stop_token: None, verified_mcp_input: page_input.is_some(), page_input,
        log_input: Some(log_input), continued_after: Some(before),
    })
}

fn save_workflow_turn(
    store: &Store, session: &str, turn: &WorkflowTurn, keep: bool,
) -> Result<(), String> {
    let value = json!(turn);
    store.commit_session_metadata(
        |data| data.sessions.iter().find(|row| row.id == session
            && row.extra.get("antigravityConversationId").and_then(Value::as_str)
                .or_else(|| conversation_id_from_linger(&row.id)) == Some(turn.thread.as_str())).map(|_| ()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("workflow turn owner");
            if keep {
                row.extra.insert(WORKFLOW_TURN.into(), value.clone());
            } else if row.extra.get(WORKFLOW_TURN) == Some(&value) {
                row.extra.remove(WORKFLOW_TURN);
            }
        },
    )?.ok_or_else(|| super::antigravity_delivery::UNKNOWN.to_owned())
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct StopAttempt {
    target: String,
    thread: String,
    cursor: super::antigravity_transcript::Cursor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continued_after: Option<transcript::Cursor>,
    account: String,
    previous_update: String,
    scope: crate::wait::StopScope,
    settled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<StopPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page_input: Option<transcript::NativeInputIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_seq: Option<u64>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct StopPage {
    id: String,
    origin: String,
    document: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct StopRun {
    thread: String,
    account: String,
    before: Option<transcript::Cursor>,
    input: Option<transcript::Cursor>,
    body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    witness: Option<PageInputWitness>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct McpStopRun {
    request: String,
    turn: AcceptedTurn,
}

fn recorded_mcp_stop_runs(row: &crate::store::Session) -> impl Iterator<Item = AcceptedTurn> + '_ {
    [MCP_STOP_RUN, PENDING_MCP_STOP_RUN].into_iter().filter_map(|key| {
        let McpStopRun { turn, .. } = serde_json::from_value(row.extra.get(key)?.clone()).ok()?;
        Some(turn)
    })
}

fn save_pending_mcp_stop_run(store: &Store, session: &str, evidence: &McpStopRun, keep: bool) -> Result<(), String> {
    let value = json!(evidence);
    store.commit_session_metadata(
        |data| data.sessions.iter().position(|row| row.id == session
            && row.extra.get("antigravityConversationId").and_then(Value::as_str)
                .or_else(|| conversation_id_from_linger(&row.id)) == Some(evidence.turn.thread.as_str())),
        |data, index| {
            let extra = &mut data.sessions[*index].extra;
            if keep {
                extra.insert(PENDING_MCP_STOP_RUN.into(), value.clone());
            } else if extra.get(PENDING_MCP_STOP_RUN) == Some(&value) {
                extra.remove(PENDING_MCP_STOP_RUN);
            }
        },
    )?.map(|_| ()).ok_or_else(|| super::antigravity_delivery::UNKNOWN.to_owned())
}

fn ordinary_native_run(store: &Store, session: &str, thread: &str, path: &Path, input: &transcript::Cursor) -> Option<AcceptedTurn> {
    let delivery = super::antigravity_delivery::native_run_for_stop(store, session, thread, input);
    let workflow = read_workflow_turn(store, session).and_then(|saved| {
        if saved.thread != thread { return None; }
        let (cursor, continued_after) = match saved.origin {
            WorkflowTurnOrigin::Desktop { input: Some(cursor), unsent: false, .. } => (cursor, None),
            WorkflowTurnOrigin::Mcp { input, before, .. } if saved.verified_mcp_input => (input, Some(before)),
            _ => return None,
        };
        (cursor == *input).then_some(AcceptedTurn { thread: saved.thread, cursor, account: Some(saved.account),
            stop_token: saved.stop_token, page_input: saved.page_input, log_input: saved.log_input,
            verified_mcp_input: saved.verified_mcp_input, continued_after })
    });
    let continuations: Vec<_> = store.read(|data| {
        data.sessions.sessions.iter().find(|row| row.id == session).into_iter()
            .flat_map(recorded_mcp_stop_runs)
            .filter(|turn| turn.thread == thread && turn.cursor == *input && turn.continued_after.is_some()
                && turn.has_mcp_input_evidence()).collect()
    });
    // A continuation can share the cursor of an earlier confirmed send.
    if let Some(turn) = delivery.into_iter().chain(workflow).chain(continuations)
        .max_by_key(|turn| turn.continued_after.as_ref().map(transcript::Cursor::offset))
    {
        return Some(turn);
    }
    let saved: Vec<StopRun> = store.read(|data| {
        data.sessions.sessions.iter().find(|row| row.id == session).into_iter().flat_map(|row| {
            [STOP_RUN, PENDING_STOP_RUN].into_iter().filter_map(|key| serde_json::from_value(row.extra.get(key)?.clone()).ok())
        }).collect()
    });
    saved.into_iter().filter(|run| run.thread == thread).find_map(|run| {
        let original = match run.input {
            Some(cursor) => cursor,
            None => {
                let matched = transcript::matching_input(path, thread, run.before.as_ref(), &run.body).ok()?;
                if !run.witness.as_ref().is_none_or(|witness| witness.matches(&matched)) { return None; }
                matched.cursor
            }
        };
        (original == *input).then(|| AcceptedTurn { thread: run.thread, cursor: original, account: Some(run.account),
            stop_token: None, continued_after: None, verified_mcp_input: false,
            page_input: run.witness.and_then(|witness| witness.input), log_input: None })
    })
}

fn stop_page_input(
    turn: &transcript::Turn, thread: &str, recorded: Option<&transcript::NativeInputIdentity>,
) -> Option<transcript::NativeInputIdentity> {
    let logged = turn.logged_input(thread).ok()?;
    if let Some(recorded) = recorded {
        return logged.matches(recorded).then(|| recorded.clone());
    }
    logged.native_identity()
}

fn matches_stop_account(recorded: Option<&AcceptedTurn>, key: &str) -> bool {
    recorded.and_then(|run| run.account.as_ref()).is_none_or(|account| *account == transcript::digest(key.as_bytes()))
}

fn save_pending_stop_run(store: &Store, session: &str, run: &StopRun, keep: bool) -> Result<(), String> {
    let value = json!(run);
    store.commit_session_metadata(
        |data| data.sessions.iter().position(|row| row.id == session
            && row.extra.get("antigravityConversationId").and_then(Value::as_str)
                .or_else(|| conversation_id_from_linger(&row.id)) == Some(run.thread.as_str())),
        |data, index| {
            let extra = &mut data.sessions[*index].extra;
            if keep {
                extra.insert(PENDING_STOP_RUN.into(), value.clone());
            } else if extra.get(PENDING_STOP_RUN) == Some(&value) {
                extra.remove(PENDING_STOP_RUN);
            }
        },
    )?.map(|_| ()).ok_or_else(stop_unknown)
}

fn stop_attempt(store: &Store, session: &str) -> Option<StopAttempt> {
    store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        serde_json::from_value(row.extra.get(STOP_ATTEMPT)?.clone()).ok()
    })
}

fn write_stop_attempt(
    store: &Store,
    session: &str,
    thread: &str,
    attempt: Option<&StopAttempt>,
) -> Result<(), String> {
    let value = attempt.map(|attempt| serde_json::to_value(attempt).expect("Antigravity stop attempt"));
    store.commit_session_metadata(
        |data| data.sessions.iter().find(|row| {
            row.id == session && row.extra.get("antigravityConversationId")
                .and_then(Value::as_str)
                .or_else(|| conversation_id_from_linger(&row.id)) == Some(thread)
        }).map(|_| ()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("stop owner");
            if let Some(value) = &value {
                row.extra.insert(STOP_ATTEMPT.into(), value.clone());
            } else {
                row.extra.remove(STOP_ATTEMPT);
            }
        },
    ).map_err(|_| stop_unknown())?.ok_or_else(stop_unknown)
}

fn stop_turn_key(
    store: &Store,
    session: &str,
    thread: Option<&str>,
    cursor: Option<&super::antigravity_transcript::Cursor>,
    scope: &crate::wait::StopScope,
) -> String {
    let account = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .and_then(|row| row.extra.get(managed::SESSION_ACCOUNT))
            .cloned()
    });
    super::antigravity_transcript::digest(
        &serde_json::to_vec(&json!([session, account, thread, cursor, scope]))
            .expect("Antigravity stop scope"),
    )
}

fn local_stop_draft(store: &Store, session: &str) -> bool {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .is_some_and(|row| {
                row.extra.get("antigravityDraft") == Some(&Value::Bool(true))
                    && !row.extra.contains_key("antigravityConversationId")
            })
    })
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapturedStopPage {
    token: String,
    native_input: transcript::NativeInputIdentity,
    account: String,
}

fn capture_stop_page(
    page: &super::grok_bot_cdp::CdpTarget, thread: &str, path: &Path, turn: &transcript::Turn,
    account: Option<&str>, expected: &transcript::NativeInputIdentity,
) -> Option<CapturedStopPage> {
    let input = json!({
        "threadId":thread,"input":serde_json::to_string(&turn.cursor).ok()?,
        "expectedClientAccount":account,"lastInput":turn.input["content"],
        "pageInput":expected,"token":crate::store::gen_id("stop-view-"),
    });
    let result = ui_call_on_with_timeout(&page.ws_url, "captureStopTarget", &input, Some(Duration::from_secs(2))).ok()?;
    let captured: CapturedStopPage = serde_json::from_value(result).ok()?;
    (captured.native_input == *expected
        && transcript::latest_input_cursor(path).is_ok_and(|current| current == turn.cursor)).then_some(captured)
}

fn probe_stop_page(store: &Store, session: &str, thread: &str, path: &Path, turn: &transcript::Turn) -> Option<String> {
    if transport_blocked() || bound_conversation(store, session).as_deref() != Some(thread) { return None; }
    let recorded = ordinary_native_run(store, session, thread, path, &turn.cursor);
    let expected = stop_page_input(turn, thread, recorded.as_ref().and_then(AcceptedTurn::stop_page_input))?;
    let profile = managed::session_profile(store, Client::Antigravity, session).ok()?;
    let port = accounts::port(profile.as_ref().and_then(|profile| profile.directory.as_deref())).ok()?;
    let page = exact_page(port, thread).ok()?;
    let captured = capture_stop_page(&page, thread, path, turn, profile.as_ref().map(|profile| profile.identity.key.as_str()), &expected)?;
    matches_stop_account(recorded.as_ref(), &captured.account).then_some(captured.token)
}

struct StopProjection {
    key: String,
    ticket: Option<String>,
    probing: bool,
    checked_at: Instant,
}

static STOP_PROJECTIONS: LazyLock<Mutex<HashMap<String, StopProjection>>> = LazyLock::new(Mutex::default);

fn project_stop_page(session: &str, key: &str, thread: String, path: PathBuf, turn: Arc<transcript::Turn>) -> Option<String> {
    use tauri::Manager;
    let app = APP.get()?.clone();
    let mut entries = STOP_PROJECTIONS.lock().ok()?;
    if let Some(entry) = entries.get(session) {
        if entry.probing { return None; }
        if entry.key == key && (entry.ticket.is_some() || entry.checked_at.elapsed() < Duration::from_millis(750)) {
            return entry.ticket.clone();
        }
    }
    if entries.values().filter(|entry| entry.probing).count() >= 8 { return None; }
    if entries.len() >= 128 && !entries.contains_key(session) {
        let oldest = entries.iter().filter(|(_, entry)| !entry.probing)
            .min_by_key(|(_, entry)| entry.checked_at).map(|(session, _)| session.clone());
        if let Some(oldest) = oldest { entries.remove(&oldest); }
    }
    entries.insert(session.to_owned(), StopProjection {
        key: key.to_owned(), ticket: None, probing: true, checked_at: Instant::now(),
    });
    drop(entries);
    let worker_session = session.to_owned();
    let worker_key = key.to_owned();
    let spawned = std::thread::Builder::new().name("antigravity-stop-view".into()).spawn(move || {
        let ticket = probe_stop_page(&app.state::<Store>(), &worker_session, &thread, &path, &turn);
        let ready = ticket.is_some();
        if let Ok(mut entries) = STOP_PROJECTIONS.lock() {
            if let Some(entry) = entries.get_mut(&worker_session).filter(|entry| entry.key == worker_key) {
                entry.ticket = ticket;
                entry.probing = false;
                entry.checked_at = Instant::now();
            }
        }
        if ready { crate::bridge::request_state_push(); }
    });
    if spawned.is_err() {
        if let Ok(mut entries) = STOP_PROJECTIONS.lock() { entries.remove(session); }
    }
    None
}

fn invalidate_stop_projection(session: &str, token: Option<&str>) {
    if let Some(token) = token {
        if let Ok(mut entries) = STOP_PROJECTIONS.lock() {
            if entries.get(session).is_some_and(|entry| entry.ticket.as_deref() == Some(token)) {
                entries.remove(session);
            }
        }
    }
}

fn stop_target_with_ticket(key: String, ticket: Option<String>) -> String {
    match ticket {
        Some(ticket) => format!("{key}.{ticket}"),
        None => key,
    }
}

fn stop_target(store: &Store, wait: &WaitState, session: &str, project: bool) -> Option<String> {
    let scope = wait.stop_scope(session);
    if let Some(thread) = bound_conversation(store, session) {
        let path = transcript_path(&thread)?;
        let turn = transcript::latest_turn(&path).ok()?;
        let key = stop_turn_key(store, session, Some(&thread), Some(&turn.cursor), &scope);
        let ticket = if project {
            project_stop_page(session, &key, thread, path, turn)
        } else {
            probe_stop_page(store, session, &thread, &path, &turn)
        };
        // The bare key permits terminal readback. A manual native click also
        // requires the page snapshot issued with this cursor.
        Some(stop_target_with_ticket(key, ticket))
    } else {
        (local_stop_draft(store, session) && scope.has_only_local_waits())
            .then(|| stop_turn_key(store, session, None, None, &scope))
    }
}

pub(crate) fn project_stop_targets(
    store: &Store,
    wait: &WaitState,
    view: Option<&str>,
    snapshot: &mut Value,
) {
    if !stop_pilot() {
        return;
    }
    let mut targets = serde_json::Map::new();
    let statuses = snapshot["sessionRuntimeStatuses"].as_object();
    let busy = statuses.into_iter().flatten().filter_map(|(id, status)| {
        matches!(status["status"].as_str(), Some("replying" | "waitingUser")).then_some(id.as_str())
    });
    for id in busy.chain(view) {
        if !targets.contains_key(id) && crate::commands::session_is_antigravity(store, id) {
            if let Some(target) = stop_target(store, wait, id, true) {
                targets.insert(id.to_owned(), json!(target));
            }
        }
    }
    snapshot["antigravityStopTargets"] = Value::Object(targets);
}

fn saved_mcp_checkpoints(store: &Store, session: &str, thread: &str) -> Vec<(transcript::Cursor, transcript::Cursor)> {
    store.read(|data| {
        let Some(row) = data.sessions.sessions.iter().find(|row| row.id == session) else { return Vec::new(); };
        let workflow = row.extra.get(WORKFLOW_TURN)
            .and_then(|value| serde_json::from_value::<WorkflowTurn>(value.clone()).ok())
            .and_then(|turn| match turn.origin {
                WorkflowTurnOrigin::Mcp { input, before, .. } if turn.thread == thread => Some((input, before)),
                _ => None,
            });
        super::antigravity_delivery::recorded_native_runs(row).chain(recorded_mcp_stop_runs(row))
            .filter(|turn| turn.thread == thread)
            .filter_map(|turn| Some((turn.cursor, turn.continued_after?)))
            .chain(workflow).collect()
    })
}

pub(crate) fn stop_before_recycle(
    store: &Store,
    wait: &WaitState,
    session: &str,
) -> Result<(), String> {
    let tracked = super::antigravity_delivery::reconcile_before_recycle(store, wait, session)?
        || store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session)
            .is_some_and(|row| row.extra.contains_key(MCP_STOP_RUN) || row.extra.contains_key(PENDING_MCP_STOP_RUN)));
    let stop = stop_attempt(store, session);
    let thread = bound_conversation(store, session);
    let continuations = thread.as_deref().map(|thread| saved_mcp_checkpoints(store, session, thread)).unwrap_or_default();
    if !stop_pilot() && !tracked && stop.is_none() && continuations.is_empty() {
        let _ = stop_legacy(Some(store), wait, session);
        return Ok(());
    }
    let latest = thread.as_deref().and_then(|thread| {
        let path = transcript_path(thread)?;
        let turn = transcript::latest_turn(&path).ok()?;
        let proof = ordinary_native_run(store, session, thread, &path, &turn.cursor);
        Some((thread, path, turn, proof))
    });
    // A replaced log can contain the same input and its old terminal record.
    // Check saved continuations before any path can use an unscoped terminal.
    if !continuations.iter().all(|(input, before)| latest.as_ref().is_some_and(|(_, path, turn, proof)| {
        let current = proof.as_ref().and_then(|proof| proof.continued_after.as_ref());
        let applies = turn.cursor == *input && current.is_some_and(|cursor| cursor == before || cursor.follows(before));
        (applies || turn.cursor.follows(before)) && transcript::checked(path, before)
    })) {
        return Err(stop_unknown());
    }
    let busy = wait.busy_session_ids().iter().any(|id| id == session);
    if !busy {
        if let Some((thread, path, turn, proof)) = &latest {
            let checkpoint = proof.as_ref().and_then(|proof| proof.continued_after.as_ref());
            let stopped = stop.as_ref().filter(|stop| stop.settled && stop.thread == *thread
                && stop.cursor == turn.cursor && stop.continued_after.as_ref() == checkpoint);
            if run_status(thread).is_some_and(|status| {
                if !status.idle() { return false; }
                if let Some(stop) = stopped {
                    return verify_delivery_account(store, session, thread, &stop.account);
                }
                if turn.terminal_completion_after(checkpoint) {
                    return checkpoint.is_none_or(|before| {
                        transcript::checked(path, before) && proof.as_ref().is_some_and(|proof| {
                            proof.matches_result_input(path, turn) && verify_workflow_turn_account(store, session, proof)
                        })
                    });
                }
                confirmed_failed_run(store, session, thread, path, turn, &status)
            }) && transcript::latest_input_cursor(path).is_ok_and(|current| current == turn.cursor) {
                return Ok(());
            }
        } else if thread.is_none() && !tracked && local_stop_draft(store, session) {
            return Ok(());
        }
    }
    // Disabling the pilot permits the old path for new sends. A tracked
    // operation still has to settle before recycling its owner.
    if !stop_pilot() && stop.is_none() {
        return Err(stop_unknown());
    }
    let target = if let Some((thread, path, turn, _)) = latest.filter(|_| !continuations.is_empty()) {
        // Keep the fallback bound to the log checked above if it rotates during recycle.
        let key = stop_turn_key(store, session, Some(thread), Some(&turn.cursor), &wait.stop_scope(session));
        stop_target_with_ticket(key, probe_stop_page(store, session, thread, &path, &turn))
    } else {
        stop_target(store, wait, session, false).ok_or_else(stop_unknown)?
    };
    stop_confirmed(store, wait, session, Some(&target), None, false).map(|_| ())
}

fn stop_legacy(store: Option<&Store>, wait: &WaitState, session_id: &str) -> Result<Value, String> {
    let _operation = WINDOW_SEND.try_lock().map_err(|_| stop_unknown())?;
    let scope = wait.stop_scope(session_id);
    let target = || {
        store.and_then(|store| bound_conversation(store, session_id))
            .or_else(|| conversation_id_from_linger(session_id)
                .filter(|id| super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id))
                .map(str::to_owned))
    };
    let Some(thread) = target() else {
        if store.is_some_and(|store| local_stop_draft(store, session_id)) && scope.has_only_local_waits() {
            let aborted = wait.abort_scoped_waits(session_id, &scope).ok_or_else(stop_unknown)?;
            return Ok(json!({"ok":true,"engine":"antigravity","stopOutcome":"localWaitCleared","aborted":aborted}));
        }
        return Err(stop_unknown());
    };
    if transport_blocked() {
        return Err(stop_unknown());
    }
    let account = store.map(|store| managed::session_profile(store, Client::Antigravity, session_id))
        .transpose()?.flatten();
    let port = accounts::port(account.as_ref().and_then(|profile| profile.directory.as_deref()))?;
    let page = exact_page(port, &thread)
        .map_err(|_| "Antigravity 未唯一定位原对话，请在原对话打开后重试".to_owned())?;
    let path = transcript_path(&thread).ok_or_else(stop_unknown)?;
    let cursor = transcript::latest_input_cursor(&path).map_err(|_| stop_unknown())?;
    let same_turn = || target().as_deref() == Some(&thread)
        && transcript::latest_input_cursor(&path).is_ok_and(|latest| latest == cursor);
    if !same_turn() {
        return Err(stop_unknown());
    }
    let request = json!({
        "threadId": thread,
        "expectedClientAccount": account.as_ref().map(|profile| profile.identity.key.as_str()),
    });
    let clicked = ui_call_on_with_timeout(&page.ws_url, "stopLegacy", &request, Some(Duration::from_secs(2)))
        .map_err(|_| stop_unknown())?;
    if clicked != true {
        return Err("Antigravity 原对话没有可用的中止按钮，未将会话标为已停止".into());
    }
    // Never clear a wait on a click alone, or clear a newer turn's wait.
    for _ in 0..20 {
        if !same_turn() {
            return Err(stop_unknown());
        }
        if run_status(&thread).is_some_and(|status| status.idle()) && same_turn() {
            let aborted = wait.abort_scoped_waits(session_id, &scope).ok_or_else(stop_unknown)?;
            return Ok(json!({"ok":true,"engine":"antigravity","stopped":true,"stopOutcome":"ended","aborted":aborted}));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(stop_unknown())
}

fn exact_page(port: u16, thread: &str) -> Result<super::grok_bot_cdp::CdpTarget, String> {
    let pages = super::grok_bot_cdp::list_page_targets(port)?;
    let route = format!("/c/{thread}");
    let mut exact = pages.into_iter().filter(|page| {
        native_page_url(&page.url).is_some_and(|url| url.path().trim_end_matches('/') == route)
            && local_page_socket(port, &page.ws_url)
    });
    let page = exact.next().ok_or("Antigravity 目标对话未显示")?;
    if exact.next().is_some() {
        return Err("Antigravity 有多个窗口正在显示同一对话".into());
    }
    Ok(page)
}

#[derive(PartialEq)]
struct NativeRunStatus {
    status: String,
    updated: String,
    not_idle: bool,
}

impl NativeRunStatus {
    fn idle(&self) -> bool { !self.not_idle && self.status == "CASCADE_RUN_STATUS_IDLE" }
    fn running(&self) -> bool { self.not_idle && self.status == "CASCADE_RUN_STATUS_RUNNING" }
}

fn run_status(thread: &str) -> Option<NativeRunStatus> {
    let conn = Connection::open_with_flags(conversation_db_path()?, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row(
        "SELECT status, last_modified_time, not_fully_idle FROM conversation_summaries WHERE conversation_id = ?1",
        [thread],
        |row| Ok(NativeRunStatus { status: row.get(0)?, updated: row.get(1)?, not_idle: row.get(2)? }),
    ).ok()
}

fn confirmed_failed_run(
    store: &Store, session: &str, thread: &str, path: &std::path::Path,
    turn: &transcript::Turn, status: &NativeRunStatus,
) -> bool {
    if !status.idle() || !turn.terminal_failure_after(None) {
        return false;
    }
    let Some(proof) = ordinary_native_run(store, session, thread, path, &turn.cursor) else {
        return false;
    };
    let checkpoint = proof.continued_after.as_ref();
    if !turn.terminal_failure_after(checkpoint)
        || !proof.matches_result_input(path, turn)
        || !proof.account.as_deref().is_some_and(|account| verify_delivery_account(store, session, thread, account))
    {
        return false;
    }
    stable_failed_run(store, session, thread, path, turn, status, checkpoint)
}

fn stable_failed_run(
    store: &Store, session: &str, thread: &str, path: &std::path::Path,
    turn: &transcript::Turn, status: &NativeRunStatus, checkpoint: Option<&transcript::Cursor>,
) -> bool {
    std::thread::sleep(Duration::from_millis(100));
    bound_conversation(store, session).as_deref() == Some(thread)
        && run_status(thread).as_ref() == Some(status)
        && checkpoint.is_none_or(|before| transcript::checked(path, before))
        && transcript::latest_turn(path).is_ok_and(|current| {
            current.cursor == turn.cursor && current.end == turn.end && current.terminal_failure_after(checkpoint)
        })
}

// True means the accepted turn needs no further busy-state observation.
fn update_delivery_wait(store: &Store, wait: &WaitState, session: &str, thread: &str, cursor: &transcript::Cursor) -> bool {
    if bound_conversation(store, session).as_deref() != Some(thread) {
        return true;
    }
    if stop_attempt(store, session).is_some_and(|stop| stop.settled && stop.thread == thread && stop.cursor == *cursor) {
        return true;
    }
    let Some(path) = transcript_path(thread) else { return false; };
    let Ok(native) = transcript::latest_turn(&path) else {
        return false;
    };
    if native.cursor != *cursor {
        return true;
    }
    let Some(status) = run_status(thread) else {
        return false;
    };
    if status.running() {
        if transcript_path(thread).and_then(|path| transcript::latest_input_cursor(&path).ok()).as_ref() != Some(cursor)
            || !run_status(thread).is_some_and(|status| status.running())
        {
            return false;
        }
        if wait.resume_replying_from_confirmed_send(session) {
            crate::bridge::request_state_push();
        }
        return true;
    }
    status.idle() && (transcript::planner_completed(&native.last)
        || confirmed_failed_run(store, session, thread, &path, &native, &status))
}

fn settle_run_observation(store: &Store, session: &str, expected: &RunObservation) {
    let mut settled = expected.clone();
    settled.pending = false;
    if let Err(error) = store.commit_session_metadata(
        |data| data.sessions.iter().find(|row| row.id == session
            && RunObservation::read(row).as_ref() == Some(expected)).map(|_| ()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("run observation owner");
            settled.save(row);
        },
    ) {
        eprintln!("[antigravity] delivery status could not be saved: {error}");
    }
}

fn watch_delivery_runs(app: tauri::AppHandle) {
    use tauri::Manager;
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    // Migrate only the accepted input still current in the original log.
    let legacy = super::antigravity_delivery::legacy_run_observations(&store);
    if !legacy.is_empty() {
        if let Err(error) = store.commit_session_metadata(
            |_| Some(()),
            |data, _| {
                for row in &mut data.sessions {
                    if !row.extra.contains_key(RUN_OBSERVATION) {
                        if let Some((_, observation)) = legacy.iter().find(|(id, _)| *id == row.id) {
                            observation.save(row);
                        }
                    }
                }
            },
        ) {
            eprintln!("[antigravity] previous delivery status could not be recovered: {error}");
        }
    }
    loop {
        let pending = store.read(|data| data.sessions.sessions.iter().filter_map(|row| {
            let observation = RunObservation::read(row)?;
            observation.pending.then(|| (row.id.clone(), observation))
        }).collect::<Vec<_>>());
        for (session, observation) in pending {
            let Ok(_window) = WINDOW_SEND.try_lock() else { break; };
            if update_delivery_wait(&store, &wait, &session, &observation.thread, &observation.cursor) {
                settle_run_observation(&store, &session, &observation);
            }
        }
        std::thread::sleep(Duration::from_millis(750));
    }
}

pub(super) fn resume_delivery_wait(
    store: &Store, wait: &WaitState, session: &str, thread: &str, cursor: &transcript::Cursor,
) {
    let pending = store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        RunObservation::read(row).filter(|observation| {
            observation.pending && observation.thread == thread && observation.cursor == *cursor
        })
    });
    if let Some(observation) = &pending {
        if update_delivery_wait(store, wait, session, thread, cursor) {
            settle_run_observation(store, session, observation);
        }
    }
}

fn stop_confirmed(
    store: &Store,
    wait: &WaitState,
    session: &str,
    target: Option<&str>,
    workflow: Option<(&str, &AcceptedTurn, Option<u64>)>,
    resume_unclicked: bool,
) -> Result<Value, String> {
    use super::antigravity_transcript::{digest, latest_input_cursor, latest_turn};
    let unknown = stop_unknown;
    let _operation = WINDOW_SEND.try_lock().map_err(|_| unknown())?;
    let account = managed::session_profile(store, Client::Antigravity, session)?;
    let scope = wait.stop_scope(session);
    let Some(thread) = bound_conversation(store, session) else {
        if local_stop_draft(store, session)
            && scope.has_only_local_waits()
            && target
                .is_some_and(|target| target == stop_turn_key(store, session, None, None, &scope))
        {
            let abandoned = wait
                .abort_scoped_waits(session, &scope)
                .ok_or_else(unknown)?;
            return Ok(
                json!({"ok":true,"engine":"antigravity","stopOutcome":"localWaitCleared","aborted":abandoned}),
            );
        }
        return Err(unknown());
    };
    if transport_blocked() {
        return Err(unknown());
    }
    let path = transcript_path(&thread).ok_or_else(unknown)?;
    let turn = latest_turn(&path).map_err(|_| unknown())?;
    let current_key = stop_turn_key(store, session, Some(&thread), Some(&turn.cursor), &scope);
    let (requested_key, projection_token) = target.map_or((None, None), |target| {
        target.split_once('.').map_or((Some(target), None), |(key, token)| (Some(key), Some(token)))
    });
    let current_request = requested_key == Some(current_key.as_str());
    if workflow.is_some_and(|(_, accepted, _)| accepted.thread != thread || accepted.cursor != turn.cursor) {
        return Err(unknown());
    }
    let ordinary = workflow.is_none().then(|| ordinary_native_run(store, session, &thread, &path, &turn.cursor)).flatten();
    let recorded = workflow.map(|(_, proof, _)| proof).or(ordinary.as_ref());
    let checkpoint = recorded.and_then(|proof| proof.continued_after.as_ref());
    if checkpoint.is_some_and(|before| !transcript::checked(&path, before))
        || recorded.is_some_and(|proof| !proof.matches_result_input(&path, &turn))
    {
        return Err(unknown());
    }
    let previous = stop_attempt(store, session).filter(|stop| {
        stop.thread == thread && stop.cursor == turn.cursor && stop.continued_after.as_ref() == checkpoint
    });
    let explicit_current_scope = current_request
        && previous.as_ref().is_some_and(|stop| Some(stop.target.as_str()) != target);
    if target.is_some_and(|target| !current_request && previous.as_ref().is_none_or(|stop| target != stop.target)) {
        return Err(unknown());
    }
    let original_input = recorded.and_then(AcceptedTurn::stop_page_input);
    let previous_input = previous.as_ref().and_then(|stop| stop.page_input.as_ref());
    if original_input.zip(previous_input).is_some_and(|(original, prior)| original != prior) {
        return Err(unknown());
    }
    let original_input = original_input.or(previous_input);
    let page_input = stop_page_input(&turn, &thread, original_input);
    if original_input.is_some() && page_input.is_none() { return Err(unknown()); }
    let port = accounts::port(
        account
            .as_ref()
            .and_then(|profile| profile.directory.as_deref()),
    )?;
    let page = exact_page(port, &thread).map_err(|_| unknown())?;
    let ui = |method, input: &Value| {
        ui_call_on_with_timeout(&page.ws_url, method, input, Some(Duration::from_secs(2)))
    };
    let identity = ui("accountIdentity", &Value::Null).map_err(|_| unknown())?;
    if let Some(account) = &account {
        accounts::verify(account, &identity)?;
    }
    let key = identity["key"]
        .as_str()
        .filter(|key| !key.is_empty())
        .ok_or_else(unknown)?;
    let account_stamp = digest(key.as_bytes());
    if !matches_stop_account(recorded, key) || previous.as_ref().is_some_and(|stop| stop.account != account_stamp)
        || workflow.is_some_and(|(_, proof, _)| proof.account.is_none() && account.is_none())
    {
        return Err(unknown());
    }
    let before = run_status(&thread).ok_or_else(unknown)?;
    let last_input = turn.input["content"].as_str().ok_or_else(unknown)?;
    let workflow_token = workflow.and_then(|(_, proof, _)| {
        proof.continued_after.is_none().then_some(proof.stop_token.as_deref()).flatten()
    });
    let request_seq = workflow.and_then(|(_, _, seq)| seq);
    let token = crate::store::gen_id("stop-");
    let mut input = json!({"threadId":thread,"expectedClientAccount":key,"lastInput":last_input,
        "pageInput":page_input,
        "previousToken":previous.as_ref().and_then(|stop| stop.token.as_deref()),
        "workflowToken":workflow_token,"token":token,"inspectOnly":previous.is_some() || !stop_pilot()});
    let armed = ui("armStop", &input).map_err(|_| unknown())?;
    if armed["armed"] != true && before.running() { invalidate_stop_projection(session, projection_token); }
    let same_turn = || latest_input_cursor(&path).is_ok_and(|current| current == turn.cursor);
    let confirmed_end = |input: &Value, previous_update: &str| {
        run_status(&thread).is_some_and(|status| status.idle() && status.updated != previous_update)
            && ui("stoppedView", input).is_ok_and(|value| value == true)
            && same_turn()
    };
    let naturally_ended = || {
        if !before.idle() || armed["busy"] != false {
            return false;
        }
        if turn.terminal_completion_after(checkpoint) {
            return true;
        }
        if !turn.terminal_failure_after(checkpoint) {
            return false;
        }
        recorded.and_then(|run| run.account.as_deref()) == Some(account_stamp.as_str())
            && stable_failed_run(store, session, &thread, &path, &turn, &before, checkpoint)
    };
    let mut evidence = if previous.as_ref().is_some_and(|stop| confirmed_end(&input, &stop.previous_update)) {
        previous
    } else if previous.is_none() && naturally_ended() {
        None
    } else {
        let scope_is_current = || same_turn() && bound_conversation(store, session).as_deref() == Some(&thread)
            && current_key == stop_turn_key(
            store, session, Some(&thread), Some(&turn.cursor), &wait.stop_scope(session),
        );
        if !stop_pilot() || !before.running() || armed["armed"] != true || !scope_is_current()
            || target.is_some() && (!current_request || projection_token.is_none_or(str::is_empty))
        {
            return Err(unknown());
        }
        let native_input: transcript::NativeInputIdentity = serde_json::from_value(armed["nativeInput"].clone()).map_err(|_| unknown())?;
        let origin = native_page_url(&page.url).ok_or_else(unknown)?.origin().ascii_serialization();
        let document = armed["documentId"].as_str().filter(|id| !id.is_empty()).ok_or_else(unknown)?.to_owned();
        let stop_page = StopPage { id: page.id.clone(), origin, document };
        input["documentId"] = json!(stop_page.document);
        let renew = if let Some(stop) = &previous {
            if !resume_unclicked || stop.settled
                || workflow.is_some_and(|(dispatch, _, _)| stop.dispatch.as_deref() != Some(dispatch))
            {
                return Err(unknown());
            }
            let changed = stop.page.as_ref().is_some_and(|prior| prior.document != stop_page.document);
            if changed {
                let original_page = stop.page.as_ref().is_some_and(|prior| {
                    !prior.id.is_empty() && prior.id == stop_page.id && prior.origin == stop_page.origin
                });
                let explicit = if workflow.is_some() { request_seq > stop.request_seq } else { current_request };
                if !explicit || !original_page || stop.page_input.as_ref() != Some(&native_input) {
                    return Err(unknown());
                }
                input["inspectOnly"] = json!(false);
                let armed = ui("armStop", &input).map_err(|_| unknown())?;
                if armed["armed"] != true || run_status(&thread).as_ref() != Some(&before) || !scope_is_current() {
                    return Err(unknown());
                }
            }
            changed
        } else {
            false
        };
        let resuming = previous.is_some() && !renew;
        let mut click = input.clone();
        click["projectionToken"] = json!(projection_token);
        let stop = if let Some(stop) = previous.as_ref().filter(|_| !renew) {
            click["resumeToken"] = json!(stop.token.as_deref().ok_or_else(unknown)?);
            stop.clone()
        } else {
            let stop = StopAttempt {
                target: target.unwrap_or(&current_key).to_owned(),
                thread: thread.clone(),
                cursor: turn.cursor.clone(),
                continued_after: checkpoint.cloned(),
                account: account_stamp,
                previous_update: before.updated,
                scope: scope.clone(),
                settled: false,
                dispatch: workflow.map(|(dispatch, _, _)| dispatch.to_owned()),
                token: Some(token),
                page: Some(stop_page),
                page_input: Some(native_input),
                request_seq,
            };
            write_stop_attempt(store, session, &thread, Some(&stop))?;
            stop
        };
        if !scope_is_current() {
            if !resuming { write_stop_attempt(store, session, &thread, previous.as_ref())?; }
            return Err(unknown());
        }
        let clicked = ui("stopArmed", &click);
        if clicked
            .as_ref()
            .is_ok_and(|value| value == &Value::Bool(false))
        {
            if !resuming { write_stop_attempt(store, session, &thread, previous.as_ref())?; }
            invalidate_stop_projection(session, projection_token);
            return Err(unknown());
        }
        let mut settled = false;
        for _ in 0..20 {
            if !same_turn() {
                return Err(unknown());
            }
            if confirmed_end(&input, &stop.previous_update) {
                settled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !settled {
            return Err(unknown());
        }
        Some(stop)
    };
    if !ui("stoppedView", &input).is_ok_and(|value| value == true)
        || !same_turn()
        || !run_status(&thread).is_some_and(|status| status.idle())
        || bound_conversation(store, session).as_deref() != Some(&thread)
    {
        return Err(unknown());
    }
    let scope = if let Some(stop) = evidence.as_mut() {
        if !stop.settled {
            stop.settled = true;
            write_stop_attempt(store, session, &thread, Some(stop))?;
        }
        if !same_turn() {
            return Err(unknown());
        }
        if explicit_current_scope { &scope } else { &stop.scope }
    } else {
        &scope
    };
    let aborted = wait
        .abort_scoped_waits(session, scope)
        .ok_or_else(unknown)?;
    Ok(json!({"ok":true,"engine":"antigravity","stopOutcome":"ended","aborted":aborted}))
}

pub fn submit(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    submit_with_delivery(store, wait, session_id, text, images, None)
}

pub(crate) fn submit_with_delivery(
    store: &Store,
    wait: &WaitState,
    session: &str,
    text: String,
    images: Vec<Value>,
    id: Option<&str>,
) -> Result<Value, String> {
    use super::antigravity_delivery::{self as ledger, Delivery, Stage, UNKNOWN};
    let workflow = id
        .and_then(|id| crate::workflows::runtime::outgoing_stamp().map(|dispatch| (id, dispatch)));
    let has_workflow_scope = workflow.as_ref().is_some_and(|(id, dispatch)| has_workflow_turn(store, session, id, dispatch));
    if (!ledger::enabled() || has_workflow_scope) && !id.is_some_and(|id| ledger::exists(store, session, id)) {
        let workflow = workflow.filter(|_| stop_pilot() || has_workflow_scope);
        // An MCP wait can disappear before routing the send. A workflow draft
        // needs a durable delivery to recover its first native thread.
        if workflow.is_none() || bound_conversation(store, session).is_some() {
            return submit_inner(store, wait, session, text, images, None, workflow);
        }
    }
    let generated_id = id.is_none();
    let _operation = ledger::OPERATION.lock().map_err(|_| UNKNOWN.to_owned())?;
    let generated;
    let id = match id {
        Some(id) => id,
        None => {
            generated = crate::store::gen_id(&format!("antigravity-{}-", std::process::id()));
            &generated
        }
    };
    let result = (|| {
        let _activity = store.reserve_reply(session, None)?;
        let mut delivery = Delivery::new(store, session, id, &text, &images)?;
        if delivery.possibly_submitted() || matches!(delivery.stage(), Stage::Accepted) {
            if delivery.reconcile(wait, Some(&images))? {
                return Ok(Value::Bool(true));
            }
            if !matches!(delivery.stage(), Stage::Unsent) {
                return Err(UNKNOWN.into());
            }
        }
        if !matches!(delivery.stage(), Stage::Ready) {
            delivery.set(Stage::Ready)?;
        }
        // A confirmed MCP continuation can carry a workflow without replacing
        // the current native USER_INPUT.
        let workflow = crate::workflows::runtime::outgoing_stamp().map(|dispatch| (id, dispatch));
        let result = submit_inner(store, wait, session, text, images, Some(&mut delivery), workflow);
        if !delivery.possibly_submitted()
            && !matches!(delivery.stage(), Stage::Accepted | Stage::Rejected { .. })
        {
            match &result {
                Ok(Value::Bool(false)) => delivery.set(Stage::Busy)?,
                Err(error) => delivery.set(Stage::Rejected {
                    error: error.clone(),
                    quota_rejected: false,
                })?,
                _ => {}
            }
        }
        result
    })();
    result.map_err(|error| {
        if generated_id && error.contains("[delivery_unknown]") {
            format!("{error} [requestId={id}]")
        } else {
            error
        }
    })
}

pub(crate) fn delivery_status(store: &Store, wait: &WaitState, session: &str, id: &str) -> Option<Value> {
    use super::antigravity_delivery::{self as ledger, UNKNOWN};
    ledger::status(store, wait, session, id).or_else(|| {
        let (original, mut turn) = read_workflow_turn_record(store, session)?;
        if turn.delivery != id || !matches!(turn.origin, WorkflowTurnOrigin::Desktop { .. }) {
            return None;
        }
        let operation = WINDOW_SEND.try_lock();
        let accepted = bound_conversation(store, session).as_deref() == Some(&turn.thread)
            && matches!(turn.origin, WorkflowTurnOrigin::Desktop { input: Some(_), unsent: false, .. });
        if accepted || operation.is_ok() && recover_desktop_workflow_turn(store, session, &original, &mut turn).is_some() {
            return Some(json!({"ok":true,"accepted":true,"requestId":id,"deliveryUnknown":false}));
        }
        if operation.is_ok() && confirm_unclicked_workflow_send(store, session, &mut turn).unwrap_or(false) {
            return Some(ledger::unsent_receipt(id));
        }
        Some(json!({"ok":false,"deliveryUnknown":true,"requestId":id,"error":UNKNOWN}))
    })
}

pub(crate) fn has_delivery(store: &Store, session: &str, id: &str) -> bool {
    super::antigravity_delivery::exists(store, session, id)
}

pub(crate) fn restore_delivery_preview(store: &Store, session: &str, id: &str, text: &str, images: &[Value]) -> bool {
    super::antigravity_delivery::restore_preview(store, session, id, text, images)
}

pub(super) fn verify_delivery_account(
    store: &Store,
    session: &str,
    thread: &str,
    stamp: &str,
) -> bool {
    delivery_page(store, session, thread, stamp).is_ok()
}

pub(crate) fn verify_workflow_turn_account(store: &Store, session: &str, turn: &AcceptedTurn) -> bool {
    bound_conversation(store, session).as_deref() == Some(&turn.thread)
        && turn.account.as_deref().is_some_and(|account| verify_delivery_account(store, session, &turn.thread, account))
}

fn delivery_page(
    store: &Store,
    session: &str,
    thread: &str,
    stamp: &str,
) -> Result<(super::grok_bot_cdp::CdpTarget, String), String> {
    let account = managed::session_profile(store, Client::Antigravity, session)?;
    let port = accounts::port(
        account
            .as_ref()
            .and_then(|profile| profile.directory.as_deref()),
    )?;
    let page = exact_page(port, thread)?;
    let identity = ui_call_on_with_timeout(
        &page.ws_url,
        "accountIdentity",
        &Value::Null,
        Some(Duration::from_secs(2)),
    )?;
    if let Some(account) = &account {
        accounts::verify(account, &identity)?;
    }
    let key = identity["key"]
        .as_str()
        .filter(|key| super::antigravity_transcript::digest(key.as_bytes()) == stamp)
        .ok_or("Antigravity 登录身份已变化")?;
    let status = ui_call_on_with_timeout(
        &page.ws_url,
        "status",
        &json!(key),
        Some(Duration::from_secs(2)),
    )?;
    if status["threadId"] != thread {
        return Err("Antigravity 目标对话已变化".into());
    }
    Ok((page, key.to_owned()))
}

fn original_workflow_send_page(
    store: &Store, session: &str, turn: &WorkflowTurn,
) -> Option<(super::grok_bot_cdp::CdpTarget, Value)> {
    if transport_blocked() || bound_conversation(store, session).as_deref() != Some(&turn.thread) {
        return None;
    }
    let token = turn.stop_token.as_deref()?;
    let (page, key) = delivery_page(store, session, &turn.thread, &turn.account).ok()?;
    Some((page, json!({"threadId":turn.thread,"expectedClientAccount":key,"token":token})))
}

// The caller holds WINDOW_SEND. Keep the recovered proof across native page reloads.
fn recover_desktop_workflow_turn(
    store: &Store, session: &str, original: &Value, turn: &mut WorkflowTurn,
) -> Option<()> {
    let WorkflowTurnOrigin::Desktop { before, body, input: None, witness, unsent: false } = &turn.origin else {
        return None;
    };
    let before = before.as_ref()?;
    let path = transcript_path(&turn.thread)?;
    let (page, proof) = original_workflow_send_page(store, session, turn)?;
    let witness = match witness {
        Some(witness) => witness.clone(),
        None => {
            let receipt = ui_call_on_with_timeout(&page.ws_url, "observeDelivery", &proof, Some(Duration::from_secs(2))).ok()?;
            if receipt["threadId"] != turn.thread {
                return None;
            }
            PageInputWitness::from_ui(&receipt)?
        }
    };
    let matched = transcript::matching_input(&path, &turn.thread, Some(before), body).ok()?;
    if !witness.matches(&matched) {
        return None;
    }
    turn.page_input = witness.input.clone();
    turn.log_input = Some(matched.identity);
    turn.origin = WorkflowTurnOrigin::Desktop {
        before: Some(before.clone()), body: body.clone(), input: Some(matched.cursor),
        witness: Some(witness), unsent: false,
    };
    let recovered = json!(turn);
    store.commit_session_metadata(
        |data| data.sessions.iter().position(|row| row.id == session
            && row.extra.get(WORKFLOW_TURN) == Some(original)
            && row.extra.get("antigravityConversationId").and_then(Value::as_str)
                .or_else(|| conversation_id_from_linger(&row.id)) == Some(turn.thread.as_str())),
        |data, index| {
            data.sessions[*index].extra.insert(WORKFLOW_TURN.into(), recovered.clone());
        },
    ).ok()??;
    forget_delivery_witness(&page, &proof);
    Some(())
}

// The caller holds WINDOW_SEND. The originating document invalidates its
// unclicked token before the durable result can authorize a new submission.
fn confirm_unclicked_workflow_send(store: &Store, session: &str, turn: &mut WorkflowTurn) -> Result<bool, String> {
    let WorkflowTurnOrigin::Desktop { input: None, witness: None, unsent, .. } = &turn.origin else {
        return Ok(false);
    };
    if *unsent { return Ok(bound_conversation(store, session).as_deref() == Some(&turn.thread)); }
    let Some((page, proof)) = original_workflow_send_page(store, session, turn) else { return Ok(false); };
    if !ui_call_on_with_timeout(&page.ws_url, "invalidateUnclickedDelivery", &proof, Some(Duration::from_secs(2)))
        .is_ok_and(|value| value == true) {
        return Ok(false);
    }
    if let WorkflowTurnOrigin::Desktop { unsent, .. } = &mut turn.origin { *unsent = true; }
    save_workflow_turn(store, session, turn, true)?;
    forget_delivery_witness(&page, &proof);
    Ok(true)
}

pub(super) enum DeliveryRecovery {
    Witnessed(String, PageInputWitness),
    Unsent,
}

pub(super) fn recover_delivery_witness(
    store: &Store,
    session: &str,
    attempt: &super::antigravity_delivery::DesktopAttempt,
) -> Option<(DeliveryRecovery, super::grok_bot_cdp::CdpTarget, Value)> {
    let (page, key) = match &attempt.page {
        Some(original) => {
            let profile = managed::session_profile(store, Client::Antigravity, session).ok()?;
            let port = accounts::port(
                profile
                    .as_ref()
                    .and_then(|profile| profile.directory.as_deref()),
            )
            .ok()?;
            let pages = super::grok_bot_cdp::list_page_targets(port).ok()?;
            let mut matching = pages.into_iter().filter(|page| {
                page.id == original.id
                    && local_page_socket(port, &page.ws_url)
                    && native_page_url(&page.url)
                        .is_some_and(|url| url.origin().ascii_serialization() == original.origin)
            });
            let page = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            let identity = ui_call_on_with_timeout(
                &page.ws_url,
                "accountIdentity",
                &Value::Null,
                Some(Duration::from_secs(2)),
            )
            .ok()?;
            if let Some(profile) = &profile {
                accounts::verify(profile, &identity).ok()?;
            }
            let key = identity["key"].as_str()?.to_owned();
            if super::antigravity_transcript::digest(key.as_bytes()) != attempt.account {
                return None;
            }
            (page, key)
        }
        None => delivery_page(store, session, attempt.thread.as_deref()?, &attempt.account).ok()?,
    };
    let proof = json!({
        "threadId":attempt.thread, "expectedClientAccount":key, "token":attempt.token,
        "previousThread":attempt.page.as_ref().map(|page| &page.previous_thread), "expectedSection":attempt.project,
    });
    let result = ui_call_on_with_timeout(&page.ws_url, "observeDelivery", &proof, Some(Duration::from_secs(2))).ok()?;
    let recovered = if let Some((thread, witness)) = delivery_thread(store, session, attempt, &result)
        .zip(PageInputWitness::from_ui(&result)) {
        DeliveryRecovery::Witnessed(thread.to_owned(), witness)
    } else if attempt.page.is_some() && ui_call_on_with_timeout(
        &page.ws_url, "invalidateUnclickedDelivery", &proof, Some(Duration::from_secs(2)),
    ).is_ok_and(|value| value == true) {
        DeliveryRecovery::Unsent
    } else {
        return None;
    };
    Some((recovered, page, proof))
}

pub(super) fn forget_delivery_witness(page: &super::grok_bot_cdp::CdpTarget, proof: &Value) {
    let _ = ui_call_on_with_timeout(&page.ws_url, "forgetDelivery", proof, Some(Duration::from_secs(1)));
}

fn delivery_thread<'a>(
    store: &Store,
    session: &str,
    attempt: &super::antigravity_delivery::DesktopAttempt,
    result: &'a Value,
) -> Option<&'a str> {
    let thread = result["threadId"]
        .as_str()
        .filter(|id| super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id))?;
    if let Some(bound) = &attempt.thread {
        return (bound == thread).then_some(thread);
    }
    let page = attempt.page.as_ref()?;
    if page.previous_thread == thread || page.known_threads.iter().any(|known| known == thread) {
        return None;
    }
    let workspace = store.session_workspace(session)?;
    list_summaries()
        .ok()?
        .iter()
        .any(|row| {
            row.conversation_id == thread
                && row.project_id == attempt.project
                && row
                    .workspace
                    .as_deref()
                    .is_some_and(|cwd| same_delivery_workspace(cwd, &workspace))
        })
        .then_some(thread)
}

fn same_delivery_workspace(left: &str, right: &str) -> bool {
    left == right || same_file::is_same_file(left, right).unwrap_or(false)
}

fn submit_inner(
    store: &Store, wait: &WaitState, session_id: &str, text: String, images: Vec<Value>,
    mut delivery: Option<&mut super::antigravity_delivery::Delivery<'_>>,
    workflow: Option<(&str, String)>,
) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(session_id)?;
    if wait.has_structured_decision(session_id) || store.read(|data| data.sessions.sessions.iter()
        .any(|row| row.id == session_id && row.extra.get("teamDecisionOnly") == Some(&Value::Bool(true)))) {
        return Err("当前会话正在等待决策，普通消息尚未发送".into());
    }
    if transport_blocked() {
        return Err("Antigravity 传输已关闭".into());
    }
    let account = managed::session_profile(store, Client::Antigravity, session_id)?;
    let bound = bound_conversation(store, session_id);
    let protect_mcp_stop = stop_pilot() && bound.is_some();
    let _scoped_window = if delivery.is_some() || workflow.is_some() || protect_mcp_stop {
        let Ok(lock) = WINDOW_SEND.try_lock() else { return Ok(Value::Bool(false)); };
        Some(lock)
    } else { None };
    if delivery.is_none() {
        if let Some(mut prior) = workflow.as_ref().and_then(|(id, dispatch)| saved_workflow_turn(store, session_id, id, dispatch)) {
            if matches!(&prior.origin, WorkflowTurnOrigin::Mcp { consumed: true, .. } | WorkflowTurnOrigin::Desktop { input: Some(_), .. }) {
                return Ok(Value::Bool(true));
            }
            if !confirm_unclicked_workflow_send(store, session_id, &mut prior)? {
                return Err(super::antigravity_delivery::UNKNOWN.into());
            }
            if !matches!(&prior.origin, WorkflowTurnOrigin::Desktop { body, .. }
                if images.is_empty() && *body == transcript::digest(text.as_bytes())) {
                return Err("投递标识已用于另一条消息".into());
            }
        }
    }

    // 0. 仅剩挂起等待（重连窗口）时留在待发队列，不走等待投递或 CDP 抢发。
    if wait.only_parked_waits(session_id) {
        return Ok(Value::Bool(false));
    }

    // 1. 如果有活跃等待，直接投递等待闭环
    if !wait.pending_request_ids(session_id).is_empty() {
        if let Some(account) = &account { verified_account_page(account, bound.as_deref())?; }
        if delivery.is_some() || workflow.is_some() || protect_mcp_stop {
            return submit_mcp_confirmed(store, wait, session_id, text, images, delivery, workflow);
        }
        return crate::commands::resolve_and_append(store, wait, session_id, text, images);
    }
    // 上一轮仍在回复中（包括 Antigravity 等后台任务唤醒时隐藏停止按钮）、
    // 回执尚未确认或模型已发起等待但尚未入队时，留在待发队列，不走 CDP 抢发。
    if wait.grok_send_should_queue(session_id) {
        return Ok(Value::Bool(false));
    }
    if workflow.is_some() && bound.is_none() && delivery.is_none() {
        return Ok(Value::Bool(false));
    }
    let _window = if _scoped_window.is_none() {
        let Ok(lock) = WINDOW_SEND.try_lock() else { return Ok(Value::Bool(false)); };
        Some(lock)
    } else { None };

    // 2. 无活跃等待时，走 CDP DOM 注入派发
    // Chromium throttles background page timers. Activate the exact native page
    // before waiting for its router/editor, without changing its viewport.
    let native_page = if let Some(account) = &account {
        verified_account_page(account, bound.as_deref())?
    } else {
        native_page_at(cdp_port(), bound.as_deref())?
    };
    // Pin the entire send to one native page. Re-discovering the first page
    // after navigation can select a different window's running conversation.
    let send_ui = |method: &str, value: &Value| ui_call_on(&native_page.ws_url, method, value);
    // A busy target must queue before image materialization, otherwise every
    // retry creates another attachment. Another page's busy flag is irrelevant.
    let snapshot = send_ui("status", &Value::Null)?;
    if send_target_is_busy(&snapshot, bound.as_deref()) { return Ok(Value::Bool(false)); }
    let display = if delivery.is_some() && !images.is_empty() {
        Some(super::antigravity_delivery::ImageDisplay::capture(&text, &images).ok_or("无法读取图片，消息尚未发送")?)
    } else { None };
    let full_text = if images.is_empty() {
        text.clone()
    } else {
        super::grok::materialize_tool_images_for_retry(
            store.session_workspace(session_id).as_deref(),
            &text,
            &images,
            snapshot["draft"].as_str().unwrap_or(""),
        )
        .ok_or_else(|| "图片收成附件失败".to_string())?
    };
    let mut foreground = super::grok_bot_cdp::CdpSession::connect(&native_page.ws_url)?;
    foreground.call("Page.bringToFront",json!({}))?;
    let workspace = store.session_workspace(session_id).ok_or("Antigravity 会话缺少项目目录")?;
    let known_summaries = list_summaries()?;
    let project_summaries=known_summaries.iter().filter(|summary|summary.workspace.as_deref().is_some_and(|cwd|crate::commands::same_workspace(cwd,&workspace))).collect::<Vec<_>>();
    let project_threads=project_summaries.iter().map(|s|s.conversation_id.clone()).collect::<Vec<_>>();
    let project_ids=project_summaries.iter().map(|s|s.project_id.clone()).filter(|id|!id.is_empty()).collect::<Vec<_>>();
    // Prepare is read-only. Navigation has its own request because replacing
    // the page can destroy CDP's evaluation context before a result is sent.
    let mut prepared=match send_ui("prepare",&json!({"threadId":bound,"workspace":workspace,"projectThreads":project_threads,"projectIds":project_ids,"text":full_text})) {
        Ok(value)=>value,
        Err(error) if error.contains("目标会话正在回复")=>return Ok(Value::Bool(false)),
        Err(error)=>return Err(error),
    };
    if let Some(account) = &account { prepared["expectedClientAccount"] = json!(account.identity.key); }
    let navigation_error=send_ui("navigate",&prepared).err();
    let mut ready = false;
    let mut stable = 0;
    for _ in 0..40 {
        match send_ui("prepared",&prepared) {
            Ok(value) if value==true=>stable+=1,
            Ok(_)=>stable=0,
            Err(error) if error.contains("ws read") || error.contains("context")=>{stable=0;},
            Err(error)=>return Err(error),
        }
        // The router updates location before React finishes replacing the editor.
        if stable >= 3 { ready = true; break; }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        if navigation_error.as_ref().is_some_and(|e|e.contains("目标会话正在回复")) ||
            send_ui("status", &Value::Null).ok().is_some_and(|s| send_target_is_busy(&s, bound.as_deref())) {return Ok(Value::Bool(false));}
        return Err(navigation_error.unwrap_or_else(||"Antigravity 未确认目标输入框".into()));
    }
    if let Some(model) = store.read(|data| data.sessions.sessions.iter().find(|s|s.id == session_id)
        .and_then(|s|s.extra.get("preferredModel")).and_then(Value::as_str).filter(|s|!s.is_empty()).map(str::to_owned)) {
        let selected = send_ui("selectModel", &json!(model))?;
        let mut confirmed = false;
        for _ in 0..30 {
            if send_ui("models", &Value::Null)?["model"] == selected["wanted"] { confirmed = true; break; }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !confirmed { return Err("Antigravity 未确认模型切换".into()); }
    }
    let mut session = super::grok_bot_cdp::CdpSession::connect(&native_page.ws_url)?;

    let record_stop_run = stop_pilot() && delivery.is_none() && workflow.is_none();
    if account.is_some() || delivery.is_some() || workflow.is_some() || record_stop_run {
        let identity = send_ui("accountIdentity", &Value::Null)?;
        if let Some(account) = &account { accounts::verify(account, &identity)?; }
        if delivery.is_some() {
            let key = identity["key"].as_str().filter(|s| !s.is_empty()).ok_or("Antigravity 未确认执行账号，消息尚未发送")?;
            prepared["expectedClientAccount"] = json!(key);
        } else if let Some(key) = identity["key"].as_str().filter(|key| !key.is_empty()) {
            prepared["expectedClientAccount"] = json!(key);
        }
    }

    let workflow_fence = if let Some((id, dispatch)) = workflow.filter(|_| delivery.is_none()) {
        let Some(key) = prepared["expectedClientAccount"].as_str() else { return Ok(Value::Bool(false)); };
        let before = if let Some(thread) = &bound {
            let Some(path) = transcript_path(thread) else { return Ok(Value::Bool(false)); };
            let Ok(cursor) = transcript::checkpoint(&path) else { return Ok(Value::Bool(false)); };
            Some((path, cursor))
        } else {
            None
        };
        Some((id, dispatch, transcript::digest(key.as_bytes()), before))
    } else {
        None
    };
    let stop_fence = if record_stop_run {
        let Some(key) = prepared["expectedClientAccount"].as_str() else { return Ok(Value::Bool(false)); };
        let before = if let Some(thread) = &bound {
            let Some(path) = transcript_path(thread) else { return Ok(Value::Bool(false)); };
            let Ok(cursor) = transcript::checkpoint(&path) else { return Ok(Value::Bool(false)); };
            Some((path, cursor))
        } else {
            None
        };
        Some((transcript::digest(key.as_bytes()), before, transcript::digest(full_text.as_bytes())))
    } else {
        None
    };

    // 4. 聚焦输入框
    let focus_expr = r#"(() => {
        const input = Array.from(document.querySelectorAll('[contenteditable="true"]')).find(e => e.getBoundingClientRect().width > 0);
        if (!input) return false;
        input.focus();
        return true;
    })()"#;
    let focused = session.eval(focus_expr)?;
    if focused.as_bool() != Some(true) {
        return Err("未找到 Antigravity 提示输入框".into());
    }

    // Empty Lexical editors lose their caret after Ctrl+A/Backspace. Insert
    // directly, and reuse an identical preserved retry instead of clearing it.
    let current = session.eval(r#"(document.activeElement?.innerText || '').trim()"#)?;
    let current = current.as_str().unwrap_or("");
    if current.is_empty() {
        session.call("Input.insertText", json!({ "text": full_text }))?;
    } else if current != full_text.trim() {
        return Err("Antigravity 输入框已有未发送内容".into());
    }
    std::thread::sleep(Duration::from_millis(150));
    let entered = session.eval(r#"(() => { const e=Array.from(document.querySelectorAll('[contenteditable="true"]')).find(e=>e.getBoundingClientRect().width>0); return (e?.innerText||'').trim(); })()"#)?;
    if entered.as_str() != Some(full_text.trim()) { return Err("Antigravity 输入框尚未接收消息，请重试".into()); }

    if let Some(delivery) = delivery.as_mut() {
        return submit_tracked_desktop(store, wait, session_id, &bound, &workspace, &account,
            &native_page, &known_summaries, &send_ui, prepared, display, delivery);
    }

    let tracks_input = workflow_fence.is_some() || stop_fence.is_some();
    let token = crate::store::gen_id("stop-send-");
    if tracks_input {
        prepared["token"] = json!(token);
        if send_ui("armDelivery", &prepared)? != true { return Ok(Value::Bool(false)); }
    }
    let pending_stop = if let Some((account, Some((path, before)), body)) = &stop_fence {
        let run = StopRun { thread: bound.clone().expect("bound stop checkpoint"), account: account.clone(),
            before: Some(before.clone()), input: None, body: body.clone(), witness: None };
        save_pending_stop_run(store, session_id, &run, true)?;
        if wait.has_pending_for_session(session_id)
            || wait.grok_send_should_queue(session_id)
            || !transcript::checkpoint(path).is_ok_and(|current| current == *before)
        {
            save_pending_stop_run(store, session_id, &run, false)?;
            let _ = send_ui("forgetDelivery", &prepared);
            return Ok(Value::Bool(false));
        }
        Some(run)
    } else {
        None
    };

    let workflow_attempt = if let Some((id, dispatch, account, Some((path, before)))) = &workflow_fence {
        let thread = bound.as_deref().expect("bound workflow checkpoint");
        let evidence = WorkflowTurn {
            delivery: (*id).to_owned(), dispatch: dispatch.clone(), thread: thread.to_owned(),
            account: account.clone(), stop_token: Some(token), page_input: None, log_input: None, verified_mcp_input: false,
            origin: WorkflowTurnOrigin::Desktop {
                before: Some(before.clone()), body: transcript::digest(full_text.as_bytes()), input: None,
                witness: None, unsent: false,
            },
        };
        save_workflow_turn(store, session_id, &evidence, true)?;
        if wait.has_pending_for_session(session_id) || !transcript::checkpoint(path).is_ok_and(|current| current == *before) {
            save_workflow_turn(store, session_id, &evidence, false)?;
            let _ = send_ui("forgetDelivery", &prepared);
            return Ok(Value::Bool(false));
        }
        Some(evidence)
    } else {
        None
    };
    // The record button shares the tooltip prefix. Use the exact send control.
    let send_error = if tracks_input {
        let result = send_ui("sendTracked", &prepared);
        if let Ok(value) = &result {
            if value["clicked"] == false {
                if let Some(evidence) = &workflow_attempt { save_workflow_turn(store, session_id, evidence, false)?; }
                if let Some(run) = &pending_stop { save_pending_stop_run(store, session_id, run, false)?; }
                let _ = send_ui("forgetDelivery", &prepared);
                if value["busy"] == true { return Ok(Value::Bool(false)); }
                return Err(value["error"].as_str().unwrap_or("Antigravity 发送前目标已变化，消息尚未发送").to_owned());
            }
        }
        result.err()
    } else {
        send_ui("send", &prepared).err()
    };

    let mut conversation = None;
    for _ in 0..40 {
        let method = if tracks_input { "observeDelivery" } else { "accepted" };
        let accepted = match send_ui(method, &prepared) {
            Ok(value) => value,
            Err(error) if error.contains("ws read") || error.contains("context") => Value::Null,
            Err(error) => return Err(error),
        };
        if let Some(id) = accepted["threadId"].as_str().filter(|id|
            super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id)) {
            let was_known = bound.is_none() && known_summaries.iter().any(|row| row.conversation_id == id);
            let project_confirmed = !was_known && (accepted["needsProjectConfirmation"] != true ||
                list_summaries().is_ok_and(|rows| rows.iter().any(|row| {
                    row.conversation_id == id && prepared["expectedSection"].as_str() == Some(row.project_id.as_str())
                        && row.workspace.as_deref().is_some_and(|cwd| crate::commands::same_workspace(cwd, &workspace))
                })));
            let witness = tracks_input.then(|| PageInputWitness::from_ui(&accepted)).flatten();
            if project_confirmed && (!tracks_input || witness.is_some()) {
                conversation = Some((id.to_owned(), witness));
                break;
            }
        }
        match send_ui("sendFailure", &prepared) {
            Ok(failure) => if let Some(error) = failure.as_str().filter(|s| !s.is_empty()) {
                if let Some(run) = &pending_stop { save_pending_stop_run(store, session_id, run, false)?; }
                if let Some(evidence) = &workflow_attempt {
                    save_workflow_turn(store, session_id, evidence, false)?;
                }
                if tracks_input { let _ = send_ui("forgetDelivery", &prepared); }
                if let Some(profile) = account.as_ref().filter(|_| workflow_fence.is_none()
                    && crate::workflows::runtime::outgoing_stamp().is_none()) {
                    let model = send_ui("models", &Value::Null).unwrap_or(Value::Null);
                    if let Some(model) = model["model"].as_str().filter(|id| !id.is_empty()) {
                        let _ = managed::after_quota_rejection(store, Client::Antigravity, profile, &workspace, model);
                    }
                }
                return Err(error.to_owned());
            },
            Err(error) if error.contains("ws read") || error.contains("context") => {},
            Err(error) => return Err(error),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (conversation, page_witness) = conversation.ok_or_else(|| send_error.unwrap_or_else(||
        "未能确认 Antigravity 已接收消息，请先查看项目中的最新会话再决定是否重发。".into()))?;
    let workflow_turn = workflow_attempt.map(|mut evidence| {
        if let WorkflowTurnOrigin::Desktop { before, body, input, witness, .. } = &mut evidence.origin {
            *witness = page_witness.clone();
            if let Some(matched) = transcript_path(&conversation)
                .and_then(|path| transcript::matching_input(&path, &conversation, before.as_ref(), body).ok())
                .filter(|matched| witness.as_ref().is_some_and(|witness| witness.matches(matched)))
            {
                *input = Some(matched.cursor);
                evidence.page_input = witness.as_ref().and_then(|witness| witness.input.clone());
                evidence.log_input = Some(matched.identity);
            }
        }
        json!(evidence)
    });
    let stop_run = stop_fence.map(|(account, before, body)| {
        let before = before.map(|(_, cursor)| cursor);
        let input = transcript_path(&conversation)
            .and_then(|path| transcript::matching_input(&path, &conversation, before.as_ref(), &body).ok())
            .filter(|matched| page_witness.as_ref().is_some_and(|witness| witness.matches(matched)))
            .map(|input| input.cursor);
        json!(StopRun { thread: conversation.clone(), account, before, input, body, witness: page_witness })
    });
    store.mutate_sessions(|data| {
        if let Some(row) = data.sessions.iter_mut().find(|s|s.id == session_id) {
            row.extra.insert("antigravityConversationId".into(), json!(conversation));
            row.extra.insert("antigravityDraft".into(), json!(false));
            if let Some(evidence) = workflow_turn {
                row.extra.insert(WORKFLOW_TURN.into(), evidence);
            }
            if let Some(evidence) = stop_run {
                row.extra.insert(STOP_RUN.into(), evidence);
                row.extra.remove(PENDING_STOP_RUN);
            }
        }
    })?;
    if tracks_input { let _ = send_ui("forgetDelivery", &prepared); }
    wait.start_replying_from_user(session_id, session_id);
    append_desktop_user_message(store, session_id, &text, &images);
    crate::bridge::request_state_push();
    Ok(Value::Bool(true))
}

fn append_desktop_user_message(store: &Store, session_id: &str, text: &str, images: &[Value]) {
    let body = crate::wait::markdown_body_with_images(text, images);
    let _ = store.op_append_message(session_id, "user".into(), body, true);
    let _ = store.op_title_opening_from_send(session_id, text);
}

fn submit_mcp_confirmed(
    store: &Store,
    wait: &WaitState,
    session: &str,
    text: String,
    images: Vec<Value>,
    mut delivery: Option<&mut super::antigravity_delivery::Delivery<'_>>,
    workflow: Option<(&str, String)>,
) -> Result<Value, String> {
    use super::antigravity_delivery::{Stage, UNKNOWN};
    crate::session_autonomy_runtime::guard_send(session, crate::busy_auto::stamp_wanted())?;
    let Some(target) = wait.front_reply_target(session) else {
        return Ok(Value::Bool(false));
    };
    let workspace = store.session_workspace(session);
    if let Some(stamped) = &workspace {
        let incoming = target.workspace.as_deref().ok_or("等待请求的项目归属待核对，消息尚未发送")?;
        if !same_delivery_workspace(stamped, incoming) {
            return Err("等待请求来自另一项目，消息尚未发送".into());
        }
    }
    let bound = bound_conversation(store, session);
    let turn = bound.as_ref().and_then(|_| capture_mcp_turn(store, session));
    // A bound reply can continue the previous USER_INPUT even when the
    // delivery pilot is enabled on its own. Fence it before the bridge consumes it.
    if turn.is_none() && (workflow.is_some() || bound.is_some()) {
        return Ok(Value::Bool(false));
    }
    let model_text = if images.is_empty() {
        text.clone()
    } else {
        super::grok::materialize_tool_images_for_retry(workspace.as_deref(), &text, &images, "")
            .ok_or("图片没有写成附件，这一轮没有发出")?
    };
    let history = super::antigravity_delivery::HistoryAnchor::capture(store, session);
    let mut stop_only = None;
    let mut ordinary_stop_only = None;
    if let Some(delivery) = delivery.as_deref_mut() {
        delivery.set(Stage::Mcp {
            request: target.request_id.clone(),
            turn: turn.clone(),
        })?;
    } else if let Some(((delivery, dispatch), turn)) = workflow.zip(turn.as_ref()) {
        let evidence = WorkflowTurn {
            dispatch, delivery: delivery.into(), thread: turn.thread.clone(),
            account: turn.account.clone().expect("verified native account"),
            stop_token: turn.stop_token.clone(),
            page_input: turn.page_input.clone(), log_input: turn.log_input.clone(),
            verified_mcp_input: turn.verified_mcp_input,
            origin: WorkflowTurnOrigin::Mcp {
                input: turn.cursor.clone(),
                before: turn.continued_after.clone().expect("MCP checkpoint"),
                request: target.request_id.clone(),
                consumed: false,
            },
        };
        save_workflow_turn(store, session, &evidence, true)?;
        stop_only = Some(evidence);
    } else if let Some(turn) = &turn {
        let evidence = McpStopRun { request: target.request_id.clone(), turn: turn.clone() };
        save_pending_mcp_stop_run(store, session, &evidence, true)?;
        ordinary_stop_only = Some(evidence);
    }
    let same_checkpoint = turn.as_ref().is_none_or(|turn| {
        bound_conversation(store, session).as_deref() == Some(&turn.thread)
            && transcript_path(&turn.thread).and_then(|path| transcript::checkpoint(&path).ok())
                == turn.continued_after
    });
    let accepted = if !same_checkpoint {
        false
    } else if target.confirms {
        wait.resolve_request_confirmed(session, &target, model_text, Vec::new())?.is_some()
    } else if wait.resolve_front_for_request(session, Some(&target), model_text, Vec::new()).is_some() {
        // The old bridge has no consumption receipt. Keep the fenced attempt
        // so a retry cannot send this continuation to another wait.
        crate::bridge::request_state_push();
        return Err(UNKNOWN.into());
    } else {
        false
    };
    if !accepted {
        if let Some(delivery) = delivery {
            delivery.set(Stage::Busy).map_err(|_| UNKNOWN.to_owned())?;
        } else if let Some(evidence) = &stop_only {
            save_workflow_turn(store, session, evidence, false)?;
        } else if let Some(evidence) = &ordinary_stop_only {
            save_pending_mcp_stop_run(store, session, evidence, false)?;
        }
        return Ok(Value::Bool(false));
    }
    let body = crate::wait::markdown_body_with_images(&text, &images);
    if let Some(delivery) = delivery {
        delivery.accept_mcp(body, &history)?;
    } else {
        let evidence = stop_only.map(|mut evidence| {
            if let WorkflowTurnOrigin::Mcp { consumed, .. } = &mut evidence.origin {
                *consumed = true;
            }
            json!(evidence)
        });
        let continuation = ordinary_stop_only.map(|evidence| json!(evidence));
        store.op_append_message_with(session, "user".into(), body, true, |row| {
            if let Some(evidence) = evidence {
                row.extra.insert(WORKFLOW_TURN.into(), evidence);
            }
            if let Some(continuation) = continuation {
                if row.extra.get(PENDING_MCP_STOP_RUN) == Some(&continuation) {
                    row.extra.remove(PENDING_MCP_STOP_RUN);
                    row.extra.insert(MCP_STOP_RUN.into(), continuation);
                }
            }
        }).map_err(|_| UNKNOWN.to_owned())?.ok_or(UNKNOWN)?;
    }
    let _ = store.op_title_opening_from_send(session, &text);
    Ok(Value::Bool(true))
}

#[allow(clippy::too_many_arguments)]
fn submit_tracked_desktop(
    store: &Store,
    wait: &WaitState,
    session: &str,
    bound: &Option<String>,
    workspace: &str,
    account: &Option<managed::Profile>,
    native_page: &super::grok_bot_cdp::CdpTarget,
    known: &[AntigravitySummary],
    ui: &impl Fn(&str, &Value) -> Result<Value, String>,
    mut prepared: Value,
    display: Option<super::antigravity_delivery::ImageDisplay>,
    delivery: &mut super::antigravity_delivery::Delivery<'_>,
) -> Result<Value, String> {
    use super::{
        antigravity_delivery::{DeliveryPage, DesktopAttempt, HistoryAnchor, Stage, UNKNOWN},
        antigravity_transcript as transcript,
    };
    prepared["token"] = json!(crate::store::gen_id("antigravity-send-"));
    let path = bound
        .as_deref()
        .map(|thread| transcript_path(thread).ok_or("Antigravity 原生日志路径不可用，消息尚未发送"))
        .transpose()?;
    let cursor = path
        .as_deref()
        .map(transcript::checkpoint)
        .transpose()
        .map_err(|_| "Antigravity 原生日志尚未就绪，消息尚未发送".to_owned())?;
    let origin = native_page_url(&native_page.url)
        .filter(|_| !native_page.id.is_empty())
        .ok_or("Antigravity 原生窗口身份不可用，消息尚未发送")?
        .origin()
        .ascii_serialization();
    let attempt = DesktopAttempt {
        account: transcript::digest(
            prepared["expectedClientAccount"]
                .as_str()
                .unwrap_or("")
                .as_bytes(),
        ),
        body: transcript::digest(prepared["text"].as_str().unwrap_or("").as_bytes()),
        token: prepared["token"].as_str().unwrap_or("").to_owned(),
        project: prepared["expectedSection"]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        thread: bound.clone(),
        cursor,
        page: Some(DeliveryPage {
            id: native_page.id.clone(),
            origin,
            previous_thread: prepared["previousThread"].as_str().unwrap_or("").to_owned(),
            known_threads: if bound.is_none() {
                known
                    .iter()
                    .map(|row| row.conversation_id.clone())
                    .collect()
            } else {
                Vec::new()
            },
        }),
        display,
        history: Some(HistoryAnchor::capture(store, session)),
        input_witness: None,
    };
    if ui("armDelivery", &prepared)? != true {
        return Err("Antigravity 未确认本次发送的原生输入位置，消息尚未发送".into());
    }
    delivery.set(Stage::Sending {
        attempt: attempt.clone(),
    })?;
    if wait.has_pending_for_session(session)
        || wait.grok_send_should_queue(session)
        || path.as_deref().is_some_and(|path| {
            !transcript::checkpoint(path).is_ok_and(|current| Some(current) == attempt.cursor)
        })
    {
        delivery.set(Stage::Busy).map_err(|_| UNKNOWN.to_owned())?;
        let _ = ui("forgetDelivery", &prepared);
        return Ok(Value::Bool(false));
    }
    if let Ok(result) = ui("sendTracked", &prepared) {
        if result["clicked"] == false {
            let error = result["error"]
                .as_str()
                .unwrap_or("Antigravity 发送前目标已变化，消息尚未发送");
            if result["busy"] == true {
                delivery.set(Stage::Busy).map_err(|_| UNKNOWN.to_owned())?;
                let _ = ui("forgetDelivery", &prepared);
                return Ok(Value::Bool(false));
            }
            delivery
                .set(Stage::Rejected {
                    error: error.to_owned(),
                    quota_rejected: false,
                })
                .map_err(|_| UNKNOWN.to_owned())?;
            let _ = ui("forgetDelivery", &prepared);
            return Err(error.to_owned());
        }
    }
    for _ in 0..40 {
        if let Ok(receipt) = ui("observeDelivery", &prepared) {
            if let Some((thread, witness)) = delivery_thread(store, session, &attempt, &receipt)
                .zip(PageInputWitness::from_ui(&receipt)) {
                if !matches!(delivery.stage(), Stage::Witnessed { .. }) {
                    delivery.witness(attempt.clone(), thread.to_owned(), witness)?;
                    let _ = ui("forgetDelivery", &prepared);
                }
                if delivery.reconcile(wait, None)? {
                    return Ok(Value::Bool(true));
                }
            }
        }
        if matches!(delivery.stage(), Stage::Witnessed { .. }) && delivery.reconcile(wait, None)? {
            return Ok(Value::Bool(true));
        }
        if let Ok(failure) = ui("sendFailure", &prepared) {
            if let Some(error) = failure.as_str().filter(|s| !s.is_empty()) {
                if matches!(delivery.stage(), Stage::Witnessed { .. }) {
                    return Err(UNKNOWN.into());
                }
                delivery
                    .set(Stage::Rejected {
                        error: error.to_owned(),
                        quota_rejected: true,
                    })
                    .map_err(|_| UNKNOWN.to_owned())?;
                let _ = ui("forgetDelivery", &prepared);
                if let Some(profile) = account.as_ref().filter(|_| crate::workflows::runtime::outgoing_stamp().is_none()) {
                    if let Some(model) = ui("models", &Value::Null)
                        .ok()
                        .and_then(|value| value["model"].as_str().map(str::to_owned))
                    {
                        let _ = managed::after_quota_rejection(
                            store,
                            Client::Antigravity,
                            profile,
                            workspace,
                            &model,
                        );
                    }
                }
                return Err(error.to_owned());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(UNKNOWN.into())
}

const DESKTOP_UI: &str = include_str!("antigravity_desktop_ui.js");

fn native_page_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    // The Electron target list includes persistent data: splash/background pages.
    // Antigravity serves its actual composer from the local application server.
    (matches!(url.scheme(), "http" | "https") && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")))
        .then_some(url)
}

fn select_send_page<'a>(targets: &'a [super::grok_bot_cdp::CdpTarget], bound: Option<&str>) -> Option<&'a super::grok_bot_cdp::CdpTarget> {
    let mut main = None;
    let mut conversation = None;
    for page in targets {
        let Some(url) = native_page_url(&page.url) else { continue; };
        let route = url.path().trim_end_matches('/');
        if let Some(id) = route.strip_prefix("/c/") {
            if bound == Some(id) { return Some(page); }
            conversation.get_or_insert(page);
        } else if route.is_empty() {
            main.get_or_insert(page);
        }
    }
    conversation.or(main)
}

fn native_page_at(port: u16, conversation: Option<&str>) -> Result<super::grok_bot_cdp::CdpTarget, String> {
    let targets = super::grok_bot_cdp::list_page_targets(port)
        .map_err(|_| format!("Antigravity 本机端口 {port} 不可用，请打开对应实例"))?;
    let page = select_send_page(&targets, conversation).ok_or("Antigravity 主页面不可用")?;
    if !local_page_socket(port, &page.ws_url) { return Err("Antigravity 账号只能使用该本机实例的页面".into()); }
    Ok(page.clone())
}

fn local_page_socket(port: u16, ws_url: &str) -> bool {
    reqwest::Url::parse(ws_url).ok().is_some_and(|url| {
        url.scheme() == "ws" && url.port() == Some(port) && url.username().is_empty()
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
    })
}

fn verified_account_page(profile: &managed::Profile, conversation: Option<&str>) -> Result<super::grok_bot_cdp::CdpTarget, String> {
    let page = native_page_at(accounts::port(profile.directory.as_deref())?, conversation)?;
    accounts::verify(profile, &ui_call_on(&page.ws_url, "accountIdentity", &Value::Null)?)?;
    Ok(page)
}

pub(crate) fn account_identity(port: u16) -> Result<Value, String> {
    let page = native_page_at(port, None)?;
    ui_call_on(&page.ws_url, "accountIdentity", &Value::Null)
}

pub(crate) fn current_account_identity(port: u16) -> Result<Value, String> {
    let targets = super::grok_bot_cdp::list_page_targets(port)
        .map_err(|_| "Antigravity 本机连接不可用，请打开对应实例")?;
    let pages = targets.iter().filter(|page| {
        native_page_url(&page.url).is_some_and(|url| {
            let route = url.path().trim_end_matches('/');
            route.is_empty() || route.starts_with("/c/")
        }) && local_page_socket(port, &page.ws_url)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(7);
    let mut identity: Option<Value> = None;
    for page in pages {
        let timeout = deadline.checked_duration_since(std::time::Instant::now())
            .ok_or("Antigravity 登录检测超时，请重新检测")?.min(Duration::from_secs(2));
        let detected = ui_call_on_with_timeout(&page.ws_url, "accountIdentity", &Value::Null, Some(timeout))
            .map_err(|_| "无法读取 Antigravity 窗口的账号，请确认已登录")?;
        if detected["key"].as_str().is_none_or(str::is_empty) {
            return Err("Antigravity 窗口尚未确认登录身份，请确认已登录".into());
        }
        if identity.as_ref().is_some_and(|previous| previous["key"] != detected["key"]) {
            return Err("检测到多个 Antigravity 账号，请指定要添加的实例目录".into());
        }
        identity = Some(detected);
    }
    identity.ok_or_else(|| "Antigravity 主页面不可用".into())
}

fn send_target_is_busy(snapshot: &Value, bound: Option<&str>) -> bool {
    snapshot["busy"] == true && snapshot["threadId"].as_str().is_some_and(|thread| match bound {
        Some(id) => id == thread,
        None => thread.is_empty(),
    })
}

fn desktop_ui() -> std::borrow::Cow<'static,str> {
    #[cfg(debug_assertions)]
    if let Some(path)=std::env::var_os("LINGER_WORKFLOW_ANTIGRAVITY_UI") {
        if let Ok(source)=fs::read_to_string(path) {return std::borrow::Cow::Owned(source);}
    }
    std::borrow::Cow::Borrowed(DESKTOP_UI)
}

fn connection_unavailable_message() -> String {
    if let Some(configured) = configured_cdp_port() {
        if relaunch_disabled() {
            return format!("Antigravity 本机连接不可用（端口 {configured}）。请用 --remote-debugging-port={configured} 启动 Antigravity 后重试。");
        }
        return format!("Antigravity 本机连接不可用（端口 {configured}），请在顶部环境检测中修复连接后重试。");
    }
    if relaunch_disabled() {
        #[cfg(windows)]
        if std::env::var_os("APPDATA").is_some_and(|path| PathBuf::from(path)
            .join("Microsoft/Windows/Start Menu/Programs/Antigravity (Linger).lnk").is_file()) {
            return "Antigravity 本机连接不可用。请保存工作并退出 Antigravity，从开始菜单打开 Antigravity (Linger)，再点重试。".into();
        }
        return "Antigravity 本机连接不可用。请保存工作并退出 Antigravity，再用 --remote-debugging-port=0 启动后重试。".into();
    }
    "Antigravity 本机连接不可用，请在顶部环境检测中修复连接后重试。".into()
}

pub fn relaunch_disabled() -> bool {
    std::env::var("LINGER_ANTIGRAVITY_NO_RELAUNCH")
        .ok()
        .is_some_and(|value| value.trim() == "1")
}

struct RelaunchGuard;

impl Drop for RelaunchGuard {
    fn drop(&mut self) {
        RELAUNCHING.store(false, Ordering::SeqCst);
    }
}

fn try_acquire_relaunch() -> Option<RelaunchGuard> {
    RELAUNCHING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| RelaunchGuard)
}

fn window_claim_blocks_relaunch() -> bool {
    if WINDOW_SEND.try_lock().is_err() || super::antigravity_delivery::OPERATION.try_lock().is_err() {
        return true;
    }
    use tauri::Manager;
    let Some(app) = APP.get() else { return false; };
    let (Some(store), Some(wait)) = (app.try_state::<Store>(), app.try_state::<WaitState>()) else {
        return false;
    };
    wait.replying_targets()
        .into_iter()
        .any(|(id, _)| crate::commands::session_is_antigravity(&store, &id))
}

#[cfg(windows)]
fn windows_shortcut_install_exe() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let shortcut = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Antigravity.lnk");
    if !shortcut.is_file() {
        return None;
    }
    let script = r#"
$ErrorActionPreference = 'Stop'
$shell = New-Object -ComObject WScript.Shell
$target = $shell.CreateShortcut($env:LINGER_ANTIGRAVITY_SHORTCUT).TargetPath
if ($target -and [IO.Path]::GetFileName($target) -ieq 'Antigravity.exe' -and (Test-Path -LiteralPath $target -PathType Leaf)) {
    Write-Output $target
}
"#;
    let output = crate::commands::no_window_command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("LINGER_ANTIGRAVITY_SHORTCUT", &shortcut)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let candidate = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    candidate.is_file().then_some(candidate)
}

#[cfg(windows)]
fn windows_install_exe() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("Programs").join("antigravity").join("Antigravity.exe"));
    let system = std::env::var_os("ProgramFiles")
        .map(|root| PathBuf::from(root).join("antigravity").join("Antigravity.exe"));
    [local, system]
        .into_iter()
        .flatten()
        .find(|exe| exe.is_file())
        .or_else(windows_shortcut_install_exe)
}

pub fn install_exe() -> Result<PathBuf, String> {
    if let Ok(raw) = std::env::var("LINGER_ANTIGRAVITY_EXE") {
        let path = PathBuf::from(raw.trim());
        if path.is_file() {
            if crate::host::is_app_translocation(&path) {
                return Err(
                    "这个应用还在磁盘映像的临时目录里。请先把它拖进「应用程序」再打开。".into(),
                );
            }
            return Ok(path);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = home_dir();
        let candidates = crate::host::macos_bundle_candidates(home.as_deref(), "Antigravity.app");
        return crate::host::find_macos_app_exe(&candidates).map_err(|error| {
            if error.starts_with("没有找到应用：") {
                "未找到 Antigravity，请先安装桌面客户端".into()
            } else {
                error
            }
        });
    }
    #[cfg(windows)]
    {
        windows_install_exe().ok_or_else(|| "未找到 Antigravity，请先安装桌面客户端".into())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        Err("当前系统暂不支持自动启动 Antigravity".into())
    }
}

#[cfg(target_os = "macos")]
fn macos_antigravity_ps() -> Result<String, String> {
    let output = Command::new("ps")
        .args(["-axww", "-o", "pid=,comm="])
        .output()
        .map_err(|e| format!("查询 Antigravity 运行状态失败: {e}"))?;
    if !output.status.success() {
        return Err(format!("查询 Antigravity 运行状态失败: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// Helpers and the standalone language_server live under Frameworks/Resources.
// Only the main executable owns Electron's single-instance lock.
fn macos_main_pids(text: &str) -> Vec<u32> {
    text.lines().filter_map(|line| {
        let (pid, command) = line.trim().split_once(char::is_whitespace)?;
        let command = command.trim();
        // ps comm supplies the executable path only; reject arguments or other bundles.
        let prefix = command.strip_suffix("/Antigravity.app/Contents/MacOS/Antigravity")?;
        if prefix.is_empty()
            || !prefix.starts_with('/')
            || prefix.ends_with(char::is_whitespace)
            || prefix.contains(" /")
        {
            return None;
        }
        pid.parse::<u32>().ok().filter(|pid| *pid > 0)
    }).collect()
}

fn official_window_running() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let text = macos_antigravity_ps()?;
        return Ok(!macos_main_pids(&text).is_empty());
    }
    #[cfg(windows)]
    {
        let script = r#"
$ErrorActionPreference = 'Stop'
$running = @(Get-CimInstance Win32_Process -Filter "Name = 'Antigravity.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine -notmatch '(?:^|\s)--type(?:=|\s)' })
if ($running.Count -gt 0) { 'running' } else { 'stopped' }
"#;
        let output = crate::commands::no_window_command("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .map_err(|e| format!("查询 Antigravity 运行状态失败: {e}"))?;
        if !output.status.success() {
            return Err(format!("查询 Antigravity 运行状态失败: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        return match String::from_utf8_lossy(&output.stdout).trim() {
            "running" => Ok(true),
            "stopped" => Ok(false),
            _ => Err("无法确认 Antigravity 运行状态，未启动新进程".into()),
        };
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        Ok(false)
    }
}

fn cdp_connected() -> bool {
    if transport_blocked() {
        return false;
    }
    let port = cdp_port();
    if !port_open(port) {
        return false;
    }
    super::grok_bot_cdp::list_page_targets(port)
        .map(|targets| select_send_page(&targets, None).is_some())
        .unwrap_or(false)
}

fn launch_debug_args(configured_port: Option<u16>) -> [String; 2] {
    let port = configured_port.unwrap_or(0);
    [
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--remote-debugging-port={port}"),
    ]
}

fn launch_debug_window(exe: &Path, configured_port: Option<u16>) -> Result<(), String> {
    let args = launch_debug_args(configured_port);
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .env_remove("ELECTRON_RUN_AS_NODE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().map_err(|e| {
        #[cfg(target_os = "macos")]
        {
            crate::host::explain_exec_error("Antigravity", &e)
        }
        #[cfg(not(target_os = "macos"))]
        {
            format!("启动 Antigravity 失败: {e}")
        }
    })?;
    eprintln!(
        "[antigravity-environment] launched {} with {}",
        exe.display(),
        args.join(" ")
    );
    Ok(())
}

fn start_official_window_if_absent(
    is_running: impl FnOnce() -> Result<bool, String>,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if is_running()? {
        return Err("Antigravity 已在运行，但本机调试连接暂不可用；已保留现有窗口，请稍后重试。".into());
    }
    launch()
}

fn require_environment_repair(running: bool, busy: bool, disabled: bool, confirmed: bool) -> Result<(), String> {
    if disabled {
        return Err("当前配置禁止自动启动 Antigravity".into());
    }
    if busy {
        return Err("Antigravity 正在处理任务，请完成后再修复".into());
    }
    if running && !confirmed {
        return Err("修复需要重启 Antigravity，请先确认".into());
    }
    Ok(())
}

#[cfg(windows)]
const WINDOWS_ANTIGRAVITY_QUIT_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$running = @(Get-CimInstance Win32_Process -Filter "Name = 'Antigravity.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine -notmatch '(?:^|\s)--type(?:=|\s)' -and
        $_.ExecutablePath -ieq $env:LINGER_ANTIGRAVITY_QUIT_EXE })
foreach ($client in $running) {
    $process = Get-Process -Id $client.ProcessId -ErrorAction SilentlyContinue
    if (-not $process) { continue }
    if ($process.Path -ine $env:LINGER_ANTIGRAVITY_QUIT_EXE) { throw 'Antigravity process identity changed' }
    # Retain a handle before requesting exit, avoiding PID reuse at fallback.
    $null = $process.Handle
    & "$env:SystemRoot\System32\taskkill.exe" /PID $client.ProcessId
    if (-not $process.WaitForExit(4000)) {
        $process.Kill()
        if (-not $process.WaitForExit(4000)) { throw 'Antigravity main process did not exit' }
    }
}
"#;

fn request_antigravity_quit(exe: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let _ = exe;
        let pids = macos_main_pids(&macos_antigravity_ps()?);
        if pids.is_empty() {
            return Ok(());
        }
        let mut cmd = Command::new("/bin/kill");
        cmd.arg("-TERM").args(pids.iter().map(u32::to_string));
        cmd
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = crate::commands::no_window_command("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS_ANTIGRAVITY_QUIT_SCRIPT])
            .env("LINGER_ANTIGRAVITY_QUIT_EXE", exe);
        cmd
    };
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        let _ = exe;
        return Err("当前系统暂不支持自动重启 Antigravity".into());
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        struct QuitHelper(std::process::Child);
        impl Drop for QuitHelper {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut helper = QuitHelper(
            cmd.stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("无法请求 Antigravity 退出: {e}"))?,
        );
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            if let Some(status) = helper.0.try_wait().map_err(|e| e.to_string())? {
                if !status.success() && official_window_running()? {
                    return Err(format!("Antigravity 退出请求失败（{status}），请检查系统权限后重试"));
                }
            }
            if !official_window_running()? {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Err("Antigravity 主进程尚未退出，请处理客户端提示后重试".into())
    }
}

/// Read-only: a listening socket alone does not prove it is the Antigravity window.
pub fn environment_status() -> Result<Value, String> {
    let connected = cdp_connected();
    let running = connected || official_window_running()?;
    let install_result = install_exe();
    let installed = install_result.is_ok();
    let busy = RELAUNCHING.load(Ordering::SeqCst) || window_claim_blocks_relaunch();
    let disabled = relaunch_disabled();
    let restart_required = running && !connected;
    let message = if connected {
        "Antigravity 已连接".to_owned()
    } else if !installed {
        install_result
            .err()
            .unwrap_or_else(|| "未找到 Antigravity，请先安装桌面客户端".to_owned())
    } else if disabled {
        "当前配置禁止自动启动 Antigravity".to_owned()
    } else if busy {
        "Antigravity 正在处理任务，请完成后再修复".to_owned()
    } else if restart_required {
        "Antigravity 已在运行但未启用本机调试连接，点击「重启并修复」即可自动恢复".to_owned()
    } else {
        "当前环境未连接".to_owned()
    };
    Ok(json!({
        "connected": connected,
        "running": running,
        "installed": installed,
        "busy": busy,
        "restartRequired": restart_required,
        "canRepair": installed && !connected && !busy && !disabled,
        "message": message,
    }))
}

/// Only a deliberate repair may close an existing app; background checks only cold-launch.
pub fn repair_environment(confirm_restart: bool) -> Result<Value, String> {
    let status = environment_status()?;
    if status["connected"] == true {
        return Ok(status);
    }
    let exe = install_exe()?;
    let _guard = try_acquire_relaunch().ok_or("正在修复，请稍候")?;
    if cdp_connected() {
        drop(_guard);
        return environment_status();
    }
    let running = official_window_running()?;
    require_environment_repair(running, window_claim_blocks_relaunch(), relaunch_disabled(), confirm_restart)?;
    if running {
        eprintln!("[antigravity-environment] stopping main process");
        request_antigravity_quit(&exe)?;
        eprintln!("[antigravity-environment] main process stopped");
    }
    let configured = configured_cdp_port();
    start_official_window_if_absent(official_window_running, || launch_debug_window(&exe, configured))?;
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if cdp_connected() {
            // Do not report the guard's own repairing state after success.
            drop(_guard);
            return environment_status();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("Antigravity 已启动，连接尚未就绪，请稍后重新检查".into())
}

fn ui_call(method: &str, value: &Value) -> Result<Value, String> {
    if transport_blocked() { return Err("Antigravity 传输已关闭".into()); }
    let port = cdp_port();
    if !port_open(port) {
        return Err(connection_unavailable_message());
    }
    let targets = super::grok_bot_cdp::list_page_targets(port)?;
    let page = select_send_page(&targets, None).ok_or("Antigravity 主页面不可用")?;
    ui_call_on(&page.ws_url, method, value)
}

fn ui_call_on(ws_url: &str, method: &str, value: &Value) -> Result<Value, String> {
    ui_call_on_with_timeout(ws_url, method, value, None)
}

fn ui_call_on_with_timeout(ws_url: &str, method: &str, value: &Value, timeout: Option<Duration>) -> Result<Value, String> {
    if transport_blocked() { return Err("Antigravity 传输已关闭".into()); }
    // Poll on the host: Electron can suspend timers while its window is hidden.
    let ui=desktop_ui();
    // Return application errors as values so CDP does not expose its exception
    // object, stack and script IDs as a full-screen error on the phone.
    let (asynchronous, await_result) = if method == "quota" { ("async ", "await ") } else { ("", "") };
    let expression = format!("({asynchronous}() => {{ try {{ const ui = {ui}; return {{ok:true,value:{await_result}ui.{method}({value})}}; }} catch (error) {{ return {{ok:false,error:String(error?.message || error)}}; }} }})()");
    let phase=match method {"models"=>"读取模型","quota"=>"读取共享额度","selectModel"=>"选择模型","prepare"=>"准备会话","accepted"=>"确认发送",_=>"操作"};
    let result = if let Some(timeout) = timeout {
        super::grok_bot_cdp::CdpSession::connect_with_timeout(ws_url, timeout).and_then(|mut session| session.eval(&expression))
    } else {
        super::grok_bot_cdp::eval_ws(ws_url, &expression)
    }.map_err(|error| format!("Antigravity {phase}失败：{error}"))?;
    decode_ui_result(phase,result)
}

fn decode_ui_result(phase: &str, result: Value) -> Result<Value,String> {
    if result["ok"] == true {
        return result.get("value").cloned().ok_or_else(||format!("Antigravity {phase}失败：客户端未返回操作结果"));
    }
    let reason=result["error"].as_str().filter(|s|!s.trim().is_empty()).unwrap_or("客户端未返回操作结果");
    Err(format!("Antigravity {phase}失败：{reason}"))
}

pub fn models_snapshot() -> Result<Value, String> { ui_call("models", &Value::Null) }

pub(crate) fn models_for_account(store: &Store, session: Option<&str>) -> Result<Value, String> {
    let profile = match session {
        Some(id) => managed::session_profile(store, Client::Antigravity, id)?,
        None => managed::active_profile(store, Client::Antigravity)?,
    };
    if let Some(profile) = profile {
        let conversation = session.and_then(|id| bound_conversation(store, id));
        let page = verified_account_page(&profile, conversation.as_deref())?;
        let mut snapshot = ui_call_on(&page.ws_url, "models", &Value::Null)?;
        // Shared quota belongs to the default instance, not necessarily this session.
        snapshot["port"] = json!(accounts::port(profile.directory.as_deref())?);
        return Ok(snapshot);
    }
    models_snapshot()
}

pub(crate) fn registered_project(workspace: &str) -> Result<Option<bool>, String> {
    let ids = ui_call("projectIdsForWorkspace", &json!(workspace))?;
    match ids.as_array() {
        None if ids.is_null() => Ok(None),
        Some(matches) if matches.len() <= 1 => Ok(Some(!matches.is_empty())),
        Some(_) => Err(format!("该目录对应多个 Antigravity 项目：{workspace}")),
        None => Err("无法读取 Antigravity 项目列表".into()),
    }
}

pub fn catalog_models() -> Value {
    models_snapshot().map(|value| value["models"].clone()).unwrap_or_else(|_| json!([]))
}

pub fn get_active_model() -> Option<String> {
    models_snapshot().ok()?.get("model")?.as_str().map(str::to_owned)
}

pub fn switch_model(model: &str) -> Result<(), String> {
    switch_model_with(model, ui_call)
}

fn switch_model_with(model: &str, invoke: impl Fn(&str, &Value) -> Result<Value, String>) -> Result<(), String> {
    let selected = invoke("selectModel", &json!(model))?;
    for _ in 0..30 {
        if invoke("models", &Value::Null)?["model"] == selected["wanted"] { return Ok(()); }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Antigravity 未确认模型切换".into())
}

#[derive(serde::Serialize)]
struct PickerModel {
    id: String,
    label: String,
    disabled: bool,
    efforts: Vec<PickerEffort>,
}

#[derive(serde::Serialize)]
struct PickerEffort {
    id: String,
    label: String,
    disabled: bool,
    default: bool,
}

const EFFORTS: &[&str] = &["Minimal", "Low", "Medium", "High", "XHigh", "Max", "Thinking"];

fn picker_models(snapshot: &Value, remembered: &Value) -> Vec<PickerModel> {
    let mut models: Vec<PickerModel> = Vec::new();
    for row in snapshot["models"].as_array().into_iter().flatten() {
        let (Some(native_id), Some(label)) = (row["id"].as_str(), row["label"].as_str()) else { continue; };
        let disabled = row["disabled"] == true;
        let variant = label.strip_suffix(')').and_then(|text| text.rsplit_once(" (")).and_then(|(name, effort)| {
            let effort = EFFORTS.iter().copied().find(|value| value.eq_ignore_ascii_case(effort))?;
            (!name.is_empty()).then_some((name, effort))
        });
        if let Some((name, effort)) = variant {
            let id = format!("antigravity-model:{name}");
            let index = models.iter().position(|model| model.id == id).unwrap_or_else(|| {
                models.push(PickerModel { id, label: name.into(), disabled: true, efforts: Vec::new() });
                models.len() - 1
            });
            let group = &mut models[index];
            group.disabled &= disabled;
            group.efforts.push(PickerEffort { id: native_id.into(), label: effort.into(), disabled, default: false });
        } else {
            models.push(PickerModel { id: native_id.into(), label: label.into(), disabled, efforts: Vec::new() });
        }
    }
    for model in &mut models {
        model.efforts.sort_by_key(|effort| EFFORTS.iter().position(|label| *label == effort.label));
        let eligible = |effort: &&PickerEffort| !effort.disabled;
        let saved = remembered.get(&model.id).and_then(Value::as_str);
        let default = model.efforts.iter().filter(eligible).find(|effort| Some(effort.id.as_str()) == saved)
            .or_else(|| model.efforts.iter().filter(eligible).find(|effort| snapshot["model"] == effort.id))
            .or_else(|| model.efforts.iter().filter(eligible).find(|effort| effort.label == "Medium"))
            .or_else(|| model.efforts.iter().find(eligible))
            .map(|effort| effort.id.clone());
        if let Some(effort) = model.efforts.iter_mut().find(|effort| Some(&effort.id) == default.as_ref()) {
            effort.default = true;
        }
    }
    models
}

fn with_model_picker(mut snapshot: Value, remembered: &Value) -> Value {
    let models = picker_models(&snapshot, remembered);
    let native = snapshot["model"].as_str().unwrap_or("");
    let selected = models.iter().find_map(|model| {
        let effort = model.efforts.iter().find(|effort| effort.id == native);
        (effort.is_some() || model.id == native).then_some((model, effort))
    });
    let mut picker = json!({"models":models,"model":snapshot["model"],"modelLabel":snapshot["modelLabel"],
        "effort":"","effortLabel":"","efforts":[]});
    if let Some((model, effort)) = selected {
        picker["model"] = json!(model.id);
        picker["modelLabel"] = json!(model.label);
        if let Some(effort) = effort {
            picker["effort"] = json!(effort.id);
            picker["effortLabel"] = json!(effort.label);
        }
    }
    // Remote phone shells are deployed independently. Older clients still
    // consume the native rows and post the original model ID directly.
    snapshot["picker"] = picker;
    snapshot
}

pub fn model_picker_catalog(store: &Store) -> Result<Value, String> {
    Ok(with_model_picker(models_for_account(store, None)?, &Value::Null))
}

fn saved_model_choices(store: &Store, session_id: &str) -> Value {
    store.read(|data| data.sessions.sessions.iter().find(|s| s.id == session_id)
        .and_then(|s| s.extra.get("antigravityModelChoices")).cloned().unwrap_or(Value::Null))
}

fn native_model_choice<'a>(snapshot: &'a Value, models: &[PickerModel], model: &str, effort: &str) -> Option<&'a Value> {
    let choice = models.iter().find(|row| row.id == model);
    let native_id = match choice {
        Some(row) if row.disabled => return None,
        Some(row) if !row.efforts.is_empty() => row.efforts.iter().find(|item| {
            !item.disabled && (item.id == effort || (effort.is_empty() && item.default))
        })?.id.as_str(),
        _ if effort.is_empty() => model,
        _ => return None,
    };
    snapshot["models"].as_array()?.iter().find(|row| {
        row["disabled"] != true && (row["id"] == native_id || row["label"] == native_id)
    })
}

/// Shown while the saved choice has not reached the native composer yet.
const DEFERRED_MODEL_NOTE: &str = "Antigravity 正在回复，已保存，下次新建回合时应用";

/// The bound native page is still running a turn (including a blocked
/// `wait_for_user_input`). Switching now would be refused or would change the
/// running turn, so the choice is only saved and applied by the next CDP send.
fn defer_model_switch(snapshot: &Value, on_thread: bool) -> bool {
    on_thread && snapshot["busy"] == true
}

/// The saved choice differs from the bound page's live model: it is applied
/// when Linger opens the next native turn (`submit_inner` selects it first).
fn model_choice_pending(snapshot: &Value, on_thread: bool, preferred: &str) -> bool {
    on_thread && !preferred.is_empty() && snapshot["model"].as_str().is_some_and(|live| !live.is_empty() && live != preferred)
}

pub fn model_snapshot(store: &Store, session_id: &str) -> Result<Value, String> {
    let mut snapshot = models_for_account(store, Some(session_id))?;
    let preferred = store.read(|data| data.sessions.sessions.iter().find(|s| s.id == session_id)
        .and_then(|s| s.extra.get("preferredModel")).and_then(Value::as_str).map(str::to_owned));
    let bound = bound_conversation(store, session_id);
    let on_thread = bound.is_some() && bound.as_deref() == snapshot["threadId"].as_str();
    if let Some(preferred) = preferred.filter(|s| !s.is_empty()) {
        if let Some(model) = snapshot["models"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == preferred || row["label"] == preferred)).cloned() {
            if model_choice_pending(&snapshot, on_thread, model["id"].as_str().unwrap_or("")) {
                snapshot["note"] = json!(if snapshot["busy"] == true { DEFERRED_MODEL_NOTE } else { "已保存，下次新建回合时应用" });
            }
            snapshot["model"] = model["id"].clone(); snapshot["modelLabel"] = model["label"].clone();
        }
    } else if bound.as_deref() != snapshot["threadId"].as_str() {
        snapshot["model"] = json!(""); snapshot["modelLabel"] = json!("客户端默认");
    }
    snapshot["effort"] = json!("");
    snapshot["efforts"] = json!([]);
    Ok(with_model_picker(snapshot, &saved_model_choices(store, session_id)))
}

pub fn set_model_options(store: &Store, session_id: &str, model: &str, effort: &str) -> Result<Value, String> {
    let snapshot = models_for_account(store, Some(session_id))?;
    let groups = picker_models(&snapshot, &saved_model_choices(store, session_id));
    let selected = native_model_choice(&snapshot, &groups, model, effort).ok_or("Antigravity 不支持此模型或推理强度")?;
    let exists = store.read(|data| data.sessions.sessions.iter().any(|s| s.id == session_id));
    if !exists { return Err("Antigravity 会话不存在".into()); }
    let on_thread = bound_conversation(store, session_id).as_deref() == snapshot["threadId"].as_str();
    // Busy: save the preference only; the next new turn selects it before sending.
    let mut deferred = defer_model_switch(&snapshot, on_thread);
    if on_thread && !deferred {
        let id = selected["id"].as_str().unwrap_or(model);
        let switched = if let Some(profile) = managed::session_profile(store, Client::Antigravity, session_id)? {
            let conversation = bound_conversation(store, session_id);
            let page = verified_account_page(&profile, conversation.as_deref())?;
            switch_model_with(id, |method, params| ui_call_on(&page.ws_url, method, params))
        } else { switch_model(id) };
        match switched {
            Ok(()) => {}
            // The turn started between the status read and the switch.
            Err(error) if error.contains("正在回复") => deferred = true,
            Err(error) => return Err(error),
        }
    }
    store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) {
            let previous = session.extra.insert("preferredModel".into(), selected["id"].clone()).unwrap_or(Value::Null);
            session.extra.insert("preferredModelLabel".into(), selected["label"].clone());
            let history = session.extra.entry("antigravityModelChoices").or_insert_with(|| json!({}));
            if !history.is_object() { *history = json!({}); }
            let previous = previous.as_str().filter(|value| !value.is_empty())
                .or_else(|| on_thread.then(|| snapshot["model"].as_str()).flatten());
            let previous = previous.and_then(|id| native_model_choice(&snapshot, &groups, id, ""));
            for row in previous.into_iter().chain([selected]) {
                let Some(id) = row["id"].as_str() else { continue; };
                if let Some(group) = groups.iter().find(|group| group.efforts.iter().any(|effort| effort.id == id)) {
                    history[&group.id] = json!(id);
                }
            }
        }
    })?;
    crate::bridge::request_state_push();
    let mut result = model_snapshot(store, session_id)?;
    if deferred {
        result["note"] = json!(DEFERRED_MODEL_NOTE);
        result["deferred"] = json!(true);
    }
    Ok(result)
}

pub(crate) fn bound_conversation(store: &Store, session_id: &str) -> Option<String> {
    store.read(|data| data.sessions.sessions.iter().find(|s| s.id == session_id)
        .and_then(|s| s.extra.get("antigravityConversationId")).and_then(Value::as_str).map(str::to_owned))
        .or_else(|| conversation_id_from_linger(session_id).map(str::to_owned))
        .filter(|id| id.len()==36 && super::chatgpt_desktop::thread_uuid(id).as_deref()==Some(id.as_str()))
}

fn bound_linger_session(store: &Store, conversation: &str) -> Option<String> {
    store.read(|data| {
        let hits=data.sessions.sessions.iter().filter(|s| s.extra.get("antigravityConversationId").and_then(Value::as_str)==Some(conversation)).map(|s|s.id.clone()).collect::<Vec<_>>();
        if hits.len()==1 { hits.into_iter().next() } else { None }
    })
}

pub fn create_session(store: &Store, cwd: &str, model: Option<&str>) -> Result<Value, String> {
    let cwd_owned = match crate::commands::workspace::claim_from_grok_cli_cwd(cwd) {
        crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) => cwd,
        _ => return Err("缺少有效项目目录".into()),
    };
    let account = managed::profile_for_creation(store, Client::Antigravity, &cwd_owned, model.unwrap_or("").trim())?;
    create_session_with_account(store, &cwd_owned, model, account)
}

pub(crate) fn create_session_for_profile(
    store: &Store,
    cwd: &str,
    model: Option<&str>,
    profile: Option<managed::Profile>,
) -> Result<Value, String> {
    let cwd_owned = match crate::commands::workspace::claim_from_grok_cli_cwd(cwd) {
        crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) => cwd,
        _ => return Err("缺少有效项目目录".into()),
    };
    create_session_with_account(store, &cwd_owned, model, profile)
}

fn create_session_with_account(
    store: &Store,
    cwd: &str,
    model: Option<&str>,
    account: Option<managed::Profile>,
) -> Result<Value, String> {
    let page = account.as_ref().map(|profile| verified_account_page(profile, None)).transpose()?;
    let chosen = model.unwrap_or("").trim();
    let preferred = if chosen.is_empty() { None } else {
        let snapshot = match &page {
            Some(page) => ui_call_on(&page.ws_url, "models", &Value::Null)?,
            None => models_snapshot()?,
        };
        Some(snapshot["models"].as_array().and_then(|rows| rows.iter().find(|row| (row["id"] == chosen || row["label"] == chosen) && row["disabled"] != true)).cloned().ok_or("Antigravity 不支持此模型")?)
    };
    let linger_id = format!("{ANTIGRAVITY_SESSION_PREFIX}draft-{}", crate::store::gen_id("local"));
    let seed = || {
        store.op_upsert_empty_session(&linger_id)?;
        store.op_restamp_workspace(&linger_id, cwd)?;
        let title = Path::new(cwd).file_name().and_then(|s| s.to_str()).unwrap_or("Antigravity");
        store.op_set_provisional_title(&linger_id, title.into())?;
        store.mutate_sessions(|data| {
            let session = data.sessions.iter_mut().find(|s| s.id == linger_id).unwrap();
            session.extra.insert("platform".into(), json!(ANTIGRAVITY_PLATFORM));
            session.extra.insert("antigravityDraft".into(), json!(true));
            session.extra.insert("preferredModel".into(), preferred.as_ref().map(|row|row["id"].clone()).unwrap_or(json!("")));
        })
    };
    if let Some(profile) = &account {
        managed::bind_session(store, Client::Antigravity, profile, &linger_id, seed)?;
    } else { seed()?; }
    crate::bridge::request_state_push();
    Ok(json!({"ok":true,"sessionId":linger_id,"workspace":cwd,"platform":ANTIGRAVITY_PLATFORM,"draft":true}))
}

pub fn navigate_session(store: &Store, session_id: &str) -> Result<(), String> {
    let Some(conv_id) = bound_conversation(store, session_id) else { return Ok(()); };
    let page = if let Some(profile) = managed::session_profile(store, Client::Antigravity, session_id)? {
        verified_account_page(&profile, Some(&conv_id))?
    } else {
        let port = cdp_port();
        if !port_open(port) { return Ok(()); }
        native_page_at(port, Some(&conv_id))?
    };

    let mut session = super::grok_bot_cdp::CdpSession::connect(&page.ws_url)?;
    let _ = session.call("Page.bringToFront", serde_json::json!({}));
    let nav_expr = format!(
        r#"(() => {{
            const target = {conv_id:?};
            if (location.href.includes(target)) return {{ switched: false }};
            const link = document.querySelector(`a[href*="${{target}}"]`);
            if (link) {{ link.click(); return {{ switched: true }}; }}
            location.href = `/c/${{target}}`;
            return {{ switched: true }};
        }})()"#
    );
    let _ = session.eval(&nav_expr);
    Ok(())
}

pub fn read_account_quota() -> Result<Value, String> {
    let mut snapshot = ui_call("quota", &Value::Null)?;
    snapshot["active"] = json!(true);
    snapshot["port"] = json!(cdp_port());
    snapshot["label"] = json!("Antigravity");
    Ok(snapshot)
}

pub(crate) fn read_display_quota() -> Result<Value, String> {
    let mut snapshot = ui_call("quota", &json!({"displayOnly":true}))?;
    snapshot["active"] = json!(true);
    snapshot["port"] = json!(cdp_port());
    snapshot["label"] = json!("Antigravity");
    Ok(snapshot)
}

pub(crate) fn registered_quota_display(profile: &managed::Profile) -> Result<Value, String> {
    let page = native_page_at(accounts::port(profile.directory.as_deref())?, None)?;
    let request = json!({"identity":profile.identity.key,"displayOnly":true});
    ui_call_on_with_timeout(&page.ws_url, "quota", &request, Some(Duration::from_secs(8)))
}

pub(crate) fn managed_quota(profile: &managed::Profile, query: managed::QuotaQuery<'_>) -> Result<Value, String> {
    let page = native_page_at(accounts::port(profile.directory.as_deref())?, None)?;
    let deadline = query.deadline.checked_duration_since(std::time::Instant::now()).ok_or("Antigravity 额度读取超时")?;
    let request = json!({"identity":profile.identity.key,"workspace":query.workspace,"model":query.model});
    ui_call_on_with_timeout(&page.ws_url, "quota", &request, Some(deadline.min(Duration::from_secs(6))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_mcp_reply_consumes_only_the_recorded_wait() {
        use std::sync::mpsc;
        let root = std::env::temp_dir().join(crate::store::gen_id(&format!("antigravity-wait-{}-", std::process::id())));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::load(root.clone());
        let session = "antigravity-fixture";
        store.op_upsert_empty_session(session).unwrap();
        let wait = WaitState::default();
        let enqueue = |request: &str| {
            let (wire, received) = mpsc::channel();
            wait.register_connection(request.into(), None, None);
            wait.set_reply_receipts(request, true);
            wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({
                "sessionId":session,"requestId":request,"message":"ready","mcpClient":"antigravity",
            })), Some(request.into()), Some(wire));
            received
        };
        let first = enqueue("request-one");
        let first_target = wait.front_reply_target(session).unwrap();
        let peer = wait.clone();
        let client = std::thread::spawn(move || {
            let frame = first.recv_timeout(Duration::from_secs(2)).unwrap().to_frame();
            assert_eq!(frame["type"], "resolveChecked");
            let mut receipt = frame["payload"].clone();
            assert_eq!(receipt["requestId"], "request-one");
            receipt["accepted"] = json!(true);
            assert!(peer.acknowledge_reply("request-one", &receipt));
        });
        let mut delivery = super::super::antigravity_delivery::Delivery::new(&store, session, "first", "continue", &[]).unwrap();
        assert_eq!(submit_mcp_confirmed(&store, &wait, session, "continue".into(), vec![], Some(&mut delivery), None).unwrap(), true);
        client.join().unwrap();
        let next = enqueue("request-two");
        assert_eq!(delivery_status(&store, &wait, session, "first").unwrap()["accepted"], true);
        assert!(wait.resolve_request_confirmed(session, &first_target, "stale".into(), vec![]).unwrap().is_none());
        assert!(next.try_recv().is_err());
        let scope = wait.stop_scope(session);
        let _next = enqueue("request-three");
        assert!(wait.abort_scoped_waits(session, &scope).is_none());
        assert_eq!(wait.pending_request_ids(session), ["request-three"]);
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn authoritative_session_rejects_wait_from_a_different_project() {
        use std::sync::mpsc;
        let root = std::env::temp_dir().join(crate::store::gen_id("antigravity-cross-project-"));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::load(root.clone());
        let session = "antigravity-bound-project";
        let another_session = "antigravity-other-project";
        for id in [session, another_session] { store.op_upsert_empty_session(id).unwrap(); }
        let project_a = root.join("project-a").to_string_lossy().into_owned();
        let project_b = root.join("project-b").to_string_lossy().into_owned();
        store.mutate_sessions(|data| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).unwrap();
            row.workspace = Some(project_a);
            row.workspace_source = Some("authoritative".into());
        }).unwrap();
        assert!(store.session_workspace_is_authoritative(session));
        for (reported, rejection) in [(Some(project_b.clone()), "另一项目"), (None, "项目归属待核对")] {
            let wait = WaitState::default();
            let enqueue = |id: &str, request: &str, cwd| {
                let (sender, receiver) = mpsc::channel();
                wait.enqueue_in_workspace(crate::wait::WaitRequest::from_frame(&json!({
                    "sessionId":id,"requestId":request,"message":"ready","mcpClient":"antigravity",
                })), None, Some(sender), cwd);
                receiver
            };
            let wrong = enqueue(session, "wrong-project", reported);
            let other = enqueue(another_session, "other-wait", Some(project_b.clone()));
            let mut delivery = super::super::antigravity_delivery::Delivery::new(
                &store, session, "intent", "private", &[],
            ).unwrap();
            let error = submit_mcp_confirmed(&store, &wait, session, "private".into(), vec![], Some(&mut delivery), None).unwrap_err();
            assert!(error.contains(rejection));
            assert!(wrong.try_recv().is_err() && other.try_recv().is_err());
            assert_eq!(wait.pending_request_ids(session), ["wrong-project"]);
            assert_eq!(wait.pending_request_ids(another_session), ["other-wait"]);
            assert!(matches!(delivery.stage(), super::super::antigravity_delivery::Stage::Ready));
        }
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    struct FixtureInstance {
        dir: PathBuf,
        config: Value,
        _child: crate::client_account_commands::AccountChild,
    }

    impl FixtureInstance {
        fn start(parent: &Path, account: &str, project: &Path, created: &str) -> Self {
            let dir = parent.join(account);
            fs::create_dir(&dir).unwrap();
            let config = json!({"revision":"initial","source":"99999999-1111-2222-3333-444444444444",
                "target":"99999999-2222-3333-4444-555555555555","created":created,"workspace":project,"account":account});
            fs::write(dir.join("mock.json"), config.to_string()).unwrap();
            let ws = std::env::var_os("LINGER_FIXTURE_WEBSOCKET").map(PathBuf::from)
                .or_else(|| {
                    let common = PathBuf::from("/tmp/linger-mobile-probe/node_modules/ws");
                    common.is_dir().then_some(common)
                }).unwrap_or_else(|| "ws".into());
            let mut command = crate::platforms::acp_cli::node_fixture_command();
            command.arg(parent.join("cdp.cjs")).arg(ws).arg(&dir).arg(parent.join("ui.js"))
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
            let mut child = crate::client_account_commands::AccountChild::spawn(&mut command).unwrap();
            let ready = dir.join("cdp-ready.json");
            let start = std::time::Instant::now();
            let port = loop {
                if let Ok(value) = fs::read_to_string(&ready) {
                    if let Ok(value) = serde_json::from_str::<Value>(&value) {
                        break value["port"].as_u64().unwrap();
                    }
                }
                assert!(child.0.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(4),
                    "Antigravity fixture did not start");
                std::thread::sleep(Duration::from_millis(20));
            };
            fs::write(dir.join("DevToolsActivePort"), format!("{port}\n/devtools/browser/fixture\n")).unwrap();
            Self { dir, config, _child: child }
        }

        fn sign_in_as(&mut self, account: &str, revision: &str) {
            self.config["account"] = json!(account);
            self.config["revision"] = json!(revision);
            fs::write(self.dir.join("mock.json"), self.config.to_string()).unwrap();
        }

        fn sent(&self) -> Vec<Value> {
            fs::read_to_string(self.dir.join("cdp.jsonl")).unwrap_or_default().lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|row| row["kind"] == "send").collect()
        }
    }

    #[test]
    fn client_accounts_managed_antigravity_execution() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-antigravity-account-test-"));
        let cleanup = Cleanup(root);
        let project = cleanup.0.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(cleanup.0.join("cdp.cjs"), include_str!("../../../tools/fixtures/antigravity-cross-session-cdp.cjs")).unwrap();
        fs::write(cleanup.0.join("ui.js"), DESKTOP_UI).unwrap();
        let [thread_a, thread_b] = ["aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "bbbbbbbb-cccc-dddd-eeee-ffffffffffff"];
        let mut instance_a = FixtureInstance::start(&cleanup.0, "a", &project, thread_a);
        let mut instance_b = FixtureInstance::start(&cleanup.0, "b", &project, thread_b);
        let port = accounts::port(Some(&instance_a.dir)).unwrap();
        assert_eq!(current_account_identity(port).unwrap(), account_identity(port).unwrap());
        let data = cleanup.0.join("store");
        let store = Store::load(data.clone());
        let request = |store: &Store, body, desktop| crate::client_accounts::handle(store, body, desktop);
        let list = |store: &Store| request(store, json!({"action":"list","clientId":"antigravity"}), true).unwrap();
        let register = |instance: &FixtureInstance| request(&store, json!({"action":"register","clientId":"antigravity",
            "path":instance.dir,"revision":list(&store)["revision"]}), true).unwrap();
        let a = register(&instance_a)["accounts"][0]["id"].clone();
        let b = register(&instance_b)["accounts"][1]["id"].clone();
        let select = |id: &Value| request(&store, json!({"action":"select","clientId":"antigravity",
            "id":id,"revision":list(&store)["revision"]}), false);
        let create = || create_session(&store, project.to_str().unwrap(), None).unwrap()["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(select(&a).unwrap()["activeId"], a);
        let old = create();
        instance_b.sign_in_as("different", "different-b");
        let before = list(&store);
        assert!(select(&b).unwrap_err().contains("身份"));
        assert_eq!(list(&store), before);
        instance_b.sign_in_as("b", "restored-b");
        assert_eq!(select(&b).unwrap()["activeId"], b);
        let new = create();
        drop(store);

        let reopened = Store::load(data);
        assert_eq!(list(&reopened)["activeId"], b);
        let send = |id, text: &str| submit(&reopened, &WaitState::default(), id, text.into(), Vec::new());
        assert_eq!(send(&new, "new account prompt").unwrap(), true);
        assert_eq!(send(&old, "original account prompt").unwrap(), true);
        assert_eq!(bound_conversation(&reopened, &old).as_deref(), Some(thread_a));
        assert_eq!(bound_conversation(&reopened, &new).as_deref(), Some(thread_b));
        instance_a.sign_in_as("b", "changed-a");
        assert!(send(&old, "must not cross account").unwrap_err().contains("身份"));
        for (instance, text) in [(&instance_a, "original account prompt"), (&instance_b, "new account prompt")] {
            let sent = instance.sent();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["text"], text);
        }

        instance_a.config["remaining"] = json!(0);
        instance_a.config["rejectQuota"] = json!(true);
        instance_a.sign_in_as("a", "verified-exhausted-a");
        request(&reopened, json!({"clientId":"antigravity","action":"select","id":a,
            "revision":list(&reopened)["revision"]}), false).unwrap();
        request(&reopened, json!({"clientId":"antigravity","action":"auto","enabled":true,
            "revision":list(&reopened)["revision"]}), false).unwrap();
        let draft = create_session(&reopened, project.to_str().unwrap(), Some("fixture")).unwrap()["sessionId"]
            .as_str().unwrap().to_owned();
        assert_eq!(list(&reopened)["activeId"], a, "baseline quota alone is insufficient to switch");
        assert!(send(&draft, "quota refusal remains with A").unwrap_err().contains("额度"));
        assert_eq!(list(&reopened)["activeId"], b);
        assert_eq!(managed::session_profile(&reopened, Client::Antigravity, &draft).unwrap().unwrap().id, a);
        assert_eq!(instance_b.sent().len(), 1, "the rejected prompt is never replayed under the backup account");
    }

    #[test]
    fn picker_groups_known_efforts_and_preserves_native_ids() {
        let native = json!({"model":"gemini-high","models":[
            {"id":"gemini-high","label":"Gemini (High)"},
            {"id":"gemini-low","label":"Gemini (Low)"},
            {"id":"gemini-medium","label":"Gemini (Medium)"},
            {"id":"claude-thinking","label":"Claude (Thinking)"},
            {"id":"preview","label":"Gemini (Preview)"},
            {"id":"disabled-low","label":"Disabled (Low)","disabled":true}
        ]});
        let saved = json!({"antigravity-model:Gemini":"gemini-low"});
        let snapshot = with_model_picker(native.clone(), &saved);
        assert_eq!(snapshot["models"], native["models"]);
        assert_eq!(snapshot["model"], "gemini-high");
        let picker = &snapshot["picker"];
        assert_eq!(picker["model"], "antigravity-model:Gemini");
        assert_eq!(picker["effort"], "gemini-high");
        assert_eq!(picker["effortLabel"], "High");
        assert_eq!(picker["models"].as_array().unwrap().len(), 4);
        assert_eq!(picker["models"][0]["efforts"][0]["id"], "gemini-low");
        assert_eq!(picker["models"][0]["efforts"][0]["default"], true);
        assert_eq!(picker["models"][1]["efforts"][0]["label"], "Thinking");
        assert_eq!(picker["models"][2]["label"], "Gemini (Preview)");
        assert_eq!(picker["models"][3]["disabled"], true);

        let groups = picker_models(&native, &saved);
        let choose = |model, effort| native_model_choice(&native, &groups, model, effort).map(|row| &row["id"]);
        assert_eq!(choose("antigravity-model:Gemini", ""), Some(&json!("gemini-low")));
        assert_eq!(choose("antigravity-model:Gemini", "gemini-medium"), Some(&json!("gemini-medium")));
        assert!(choose("antigravity-model:Gemini", "claude-thinking").is_none());
        assert!(choose("antigravity-model:Disabled", "disabled-low").is_none());
        assert_eq!(choose("gemini-high", ""), Some(&json!("gemini-high")));
        assert_eq!(choose("Gemini (High)", ""), Some(&json!("gemini-high")));
    }

    #[test]
    fn picker_defaults_to_an_enabled_effort_when_the_saved_variant_disappears() {
        let native = json!({"model":"other","models":[
            {"id":"low","label":"Gemini (Low)"},
            {"id":"mid","label":"Gemini (Medium)"},
            {"id":"high","label":"Gemini (High)","disabled":true},
            {"id":"other","label":"Other"}
        ]});
        let groups = picker_models(&native, &json!({"antigravity-model:Gemini":"high"}));
        assert_eq!(native_model_choice(&native, &groups, "antigravity-model:Gemini", "").unwrap()["id"], "mid");
        assert!(native_model_choice(&native, &groups, "antigravity-model:Gemini", "high").is_none());
    }

    #[test]
    fn send_busy_belongs_to_the_exact_target_not_another_window() {
        let source = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let target = "11111111-2222-3333-4444-555555555555";
        let snapshot = json!({"busy":true,"threadId":source});
        assert!(send_target_is_busy(&snapshot, Some(source)));
        assert!(!send_target_is_busy(&snapshot, Some(target)));
        assert!(!send_target_is_busy(&snapshot, None), "another chat cannot block a new draft");
        assert!(send_target_is_busy(&json!({"busy":true,"threadId":""}), None));
        assert!(!send_target_is_busy(&json!({"busy":false,"threadId":target}), Some(target)));
        assert!(!send_target_is_busy(&json!({"busy":true}), Some(target)), "missing identity is not a busy receipt");
    }

    #[test]
    fn send_selects_the_bound_native_page_even_when_another_page_is_first() {
        use super::super::grok_bot_cdp::CdpTarget;
        let target = "11111111-2222-3333-4444-555555555555";
        let pages = [
            CdpTarget { id:"other".into(), title:String::new(), url:"https://127.0.0.1:49152/c/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(), ws_url:"ws://other".into() },
            CdpTarget { id:"target".into(), title:String::new(), url:format!("https://localhost:49152/c/{target}/?section=project#view"), ws_url:"ws://target".into() },
        ];
        assert_eq!(select_send_page(&pages, Some(target)).unwrap().ws_url, "ws://target");
        assert_eq!(select_send_page(&pages, None).unwrap().ws_url, "ws://other");
        assert!(select_send_page(&[], Some(target)).is_none());
    }

    #[test]
    fn home_page_is_selected_behind_splash_and_background_pages() {
        use super::super::grok_bot_cdp::CdpTarget;
        let target = |url: &str| CdpTarget { id: String::new(), title: String::new(), url: url.into(), ws_url: String::new() };
        let pages = [
            target("data:text/html,splash"),
            target("https://example.test/?redirect=/c/other"),
            target("https://127.0.0.1:49152/?section=project"),
            target("about:blank"),
        ];
        assert_eq!(select_send_page(&pages, None).unwrap().url, pages[2].url);
        assert!(select_send_page(&pages[..2], None).is_none());
    }

    #[test]
    fn antigravity_long_task_renews_only_its_exact_live_thread() {
        let dir = std::env::temp_dir().join(format!("linger-antigravity-long-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let thread = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let id = "antigravity-draft-long";
        let other = "antigravity-other";
        store.mutate_sessions(|data| data.sessions = serde_json::from_value(json!([
            {"id":id,"title":"Same title","platform":"antigravity","antigravityConversationId":thread,"messages":[]},
            {"id":other,"title":"Same title","platform":"antigravity","antigravityConversationId":"11111111-2222-3333-4444-555555555555","messages":[]}
        ])).unwrap()).unwrap();
        let wait = WaitState::default();
        wait.start_replying_from_user(id, id);
        wait.start_replying_from_user(other, other);
        let since = wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        for minute in 1..=180 {
            let now = since + minute * 60_000;
            confirm_runtime_snapshot(&store, &wait, &json!({"threadId":thread,"busy":true}), now);
            let expired = wait.sweep_replying(now);
            assert!(!expired.iter().any(|(expired,_)| expired == id));
            assert_eq!(wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"], since);
        }
        assert!(!wait.is_replying(other), "another conversation cannot inherit this thread's running signal");
        assert!(wait.end_replying(id));
        confirm_runtime_snapshot(&store, &wait, &json!({"threadId":thread,"busy":true}), since + 181 * 60_000);
        assert!(!wait.is_replying(id), "late running snapshots do not revive stopped turns");

        wait.start_replying_from_user(id, id);
        let since = wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        for snapshot in [json!({"threadId":thread,"busy":false}), json!({"busy":true}), json!({"threadId":"wrong","busy":true})] {
            confirm_runtime_snapshot(&store, &wait, &snapshot, since + 29 * 60_000);
        }
        assert!(wait.sweep_replying(since + 30 * 60_000).iter().any(|(expired,_)| expired == id));
        drop(store);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "read-only native evidence; writes only to a temporary copied store"]
    fn native_saved_mcp_sessions_recover_projects_and_mirrors() {
        let source = PathBuf::from(std::env::var_os("APPDATA").unwrap()).join("com.linger.app/sessions.json");
        let root = std::env::temp_dir().join(format!("linger-anti-native-{}-{}",std::process::id(),crate::store::now_ms()));
        fs::create_dir_all(&root).unwrap();
        fs::copy(source,root.join("sessions.json")).unwrap();
        let store = Store::load(root.clone());
        let ids = store.read(|data|data.sessions.sessions.iter().filter(|s|
            s.extra.get("platform").and_then(Value::as_str)==Some(ANTIGRAVITY_PLATFORM)
                && crate::cursor_identity::looks_minted(&s.id) && !s.workspace_is_authoritative())
            .map(|s|s.id.clone()).collect::<Vec<_>>());
        assert!(!ids.is_empty(),"native snapshot contains ungrouped MCP rows");
        let summaries=list_summaries().unwrap();
        let recovered=reconcile_transcripts(&store,&summaries).unwrap();
        assert_eq!(recovered,ids.len());
        assert_eq!(reconcile_transcripts(&store,&summaries).unwrap(),0);
        let mirror=crate::mirror::MirrorRuntime::new(std::sync::Arc::new(crate::mirror::store::UnavailableBubbles));
        let mut results=Vec::new();
        for id in ids {
            assert!(store.session_workspace_is_authoritative(&id));
            let native=bound_conversation(&store,&id).unwrap();
            mirror.register_external_source(&id);
            mirror.subscribe(&id,"antigravity-native-readonly");
            replay_path(&mirror,&id,&transcript_path(&native).unwrap());
            let snapshot=mirror.snapshot(&id);
            let steps=snapshot["steps"].as_array().unwrap().len();
            assert!(steps>0,"MCP alias mirrors real native transcript");
            results.push(json!({"session":id,"conversation":native,"workspace":store.session_workspace(&id),"steps":steps}));
        }
        println!("{}",json!({"ok":true,"recovered":recovered,"rows":results,"promptsSent":0,"userStoreChanged":false}));
        drop(store); let _=fs::remove_dir_all(root);
    }

    #[test]
    fn authoritative_native_replay_updates_late_completed_tool_output() {
        let mirror=crate::mirror::MirrorRuntime::new(std::sync::Arc::new(crate::mirror::store::UnavailableBubbles));
        let id="mcp-123-1";
        mirror.register_external_source(id);
        mirror.subscribe(id,"native-test");
        for output in ["", "late output"] {
            let text=[json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{}}]}),
                json!({"step_index":2,"type":"GENERIC","status":"DONE","content":output})]
                .iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
            mirror.ingest_stream(&json!({"composerId":id,"authoritative":true,"bubbles":transcript_bubbles(&text)}));
        }
        let snapshot=mirror.snapshot(id);
        assert!(snapshot.to_string().contains("late output"));
    }

    #[test]
    fn native_truncated_waits_match_only_typed_long_message_prefixes() {
        let message = "项目分组\\n和镜像\"中文🙂".repeat(90);
        let raw = json!({"followups":["检查项目"],"message":message,"sessionId":"mcp-123-1"}).to_string();
        let cut = raw.char_indices().nth(220).unwrap().0;
        let truncated = format!("{}\n<truncated 1285 bytes>", &raw[..cut]);
        let call = json!({"name":"call_mcp_tool","args":{"ServerName":"\"linger\"","ToolName":"\"wait_for_user_input\"","Arguments":truncated}});
        assert!(wait_call_matches(&call,"mcp-123-1",&message));
        assert!(!wait_call_matches(&call,"mcp-123-1","different message"));
        let mut diagnostic = call.clone(); diagnostic["name"] = json!("run_command");
        assert!(!wait_call_matches(&diagnostic,"mcp-123-1",&message));
        let short = json!({"name":"call_mcp_tool","args":{"ServerName":"linger","ToolName":"wait_for_user_input","Arguments":"{\"message\":\"short\n<truncated 99 bytes>"}});
        assert!(!wait_call_matches(&short,"mcp-123-1","short repeated title"));
        let complete = json!({"name":"mcp_linger_wait_for_user_input","args":{"message":message,"sessionId":"mcp-999-9"}});
        assert!(!wait_call_matches(&complete,"mcp-123-1",&message));
    }

    #[test]
    fn legacy_mcp_recovery_preserves_session_and_rejects_ambiguous_projects() {
        let root = std::env::temp_dir().join(format!("linger-anti-recover-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(root.join("store"));
        let message = "已完成项目操作".repeat(100);
        for id in ["mcp-123-1", "mcp-123-2", "mcp-123-3"] {
            store.op_upsert_empty_session(id).unwrap();
            store.op_append_message(id,"assistant".into(),message.clone(),true).unwrap();
        }
        store.mutate_sessions(|data| for row in &mut data.sessions { row.extra.insert("platform".into(),json!("antigravity")); }).unwrap();
        let summary = AntigravitySummary { conversation_id:"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(), project_id:"p".into(), title:"same title".into(), workspace:Some("C:/project-a".into()), status:"CASCADE_RUN_STATUS_IDLE".into(), last_modified_time:String::new(), not_fully_idle:false };
        let record = json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"call_mcp_tool","args":{"ServerName":"linger","ToolName":"wait_for_user_input","Arguments":json!({"sessionId":"mcp-123-1","message":message}).to_string()}}]}).to_string();
        let candidates = vec![("mcp-123-1".into(),message.clone()),("mcp-123-2".into(),message.clone())];
        let mut other = summary.clone(); other.conversation_id="bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee".into(); other.workspace=Some("C:/project-b".into());
        assert_eq!(reconcile_evidence(&store,&candidates,&[(&summary,record.clone()),(&other,record.clone())]).unwrap(),0);
        assert_eq!(reconcile_evidence(&store,&candidates,&[(&summary,record)]).unwrap(),1);
        assert_eq!(bound_conversation(&store,"mcp-123-1").as_deref(),Some(summary.conversation_id.as_str()));
        assert!(store.session_workspace_is_authoritative("mcp-123-1"));
        assert!(bound_conversation(&store,"mcp-123-2").is_none());
        let request=crate::wait::WaitRequest::from_frame(&json!({"payload":{"sessionId":"mcp-123-1","message":"新一轮"}}));
        assert_eq!(wait_owner(&store,&request),Some(("mcp-123-1".into(),"C:/project-a".into())));
        assert_eq!(store.read(|d|d.sessions.sessions.len()),3,"recovery keeps stable rows, messages and selections");
        drop(store); let _=fs::remove_dir_all(root);
    }

    #[test]
    fn antigravity_ui_errors_are_readable_and_success_values_are_preserved() {
        let reason="未找到对应的 Antigravity 项目。请在电脑 Antigravity 中添加此目录，再重发消息：C:/work/activation-code-admin";
        let error=decode_ui_result("准备会话",json!({"ok":false,"error":reason})).unwrap_err();
        assert_eq!(error,format!("Antigravity 准备会话失败：{reason}"));
        assert!(!error.contains("Runtime.evaluate"));
        for value in [Value::Null,json!(true),json!(false),json!({"ok":true,"threadId":"native"})] {
            assert_eq!(decode_ui_result("操作",json!({"ok":true,"value":value})).unwrap(),value);
        }
        for result in [Value::Null,json!({"ok":true}),json!({"ok":false,"error":""})] {
            assert!(decode_ui_result("操作",result).unwrap_err().contains("未返回操作结果"));
        }
    }

    #[test]
    fn antigravity_project_drafts_are_local_authoritative_and_do_not_require_desktop() {
        let root=std::env::temp_dir().join(format!("linger-anti-drafts-{}-{}",std::process::id(),crate::store::now_ms()));
        fs::create_dir_all(&root).unwrap();
        let store=Store::load(root.join("store"));
        test_block_transport(true);
        let a=create_session(&store,root.to_str().unwrap(),None).unwrap();
        let b=create_session(&store,root.to_str().unwrap(),None).unwrap();
        test_block_transport(false);
        assert_ne!(a["sessionId"],b["sessionId"]);
        for result in [a,b] {
            let id=result["sessionId"].as_str().unwrap();
            assert!(store.session_workspace_is_authoritative(id));
            assert!(bound_conversation(&store,id).is_none(),"draft ids must never become native routes");
        }
        drop(store);let _=fs::remove_dir_all(root);
    }

    #[test]
    fn antigravity_transcript_mirror_tracks_results_errors_and_omits_waits() {
        let text=[
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\"","toolSummary":"\"Run unit tests\""}}]}),
            json!({"step_index":2,"type":"GENERIC","status":"ERROR","content":"Created At: 2026-12-12T11:59:36+08:00\nCompleted At: 2026-12-12T11:59:38+08:00\nCommand exited with code 1.\n\nCommand output:\ntest failed"}),
            json!({"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","content":"已修复"}),
            json!({"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"call_mcp_tool","args":{"ServerName":"\"linger\"","ToolName":"\"wait_for_user_input\"","Arguments":"{}"}}]}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let rows=transcript_bubbles(&text);
        assert_eq!(rows.len(),2);
        assert_eq!(rows[0]["tool"]["status"],"error");
        assert_eq!(rows[0]["tool"]["arg"],"Run unit tests");
        assert_eq!(rows[0]["tool"]["display"]["command"],"cargo test");
        assert_eq!(rows[0]["tool"]["display"]["exitCode"],1);
        assert_eq!(rows[0]["toolResult"],"test failed");
        assert_eq!(rows[1]["text"],"已修复");
        assert_eq!(rows[1]["live"],false);
        let parallel=[
            json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"first","args":{}},{"name":"second","args":{}}]}),
            json!({"step_index":2,"type":"GENERIC","status":"DONE","content":"Created At: 2026-12-12T11:59:36+08:00\nfirst output"}),
            json!({"step_index":3,"type":"GENERIC","status":"DONE","content":"Created At: 2026-12-12T11:59:37+08:00\nsecond output"}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let rows=transcript_bubbles(&parallel);
        assert_eq!(rows.len(),2,"parallel outputs pair 1-to-1 without orphan 工具输出 rows");
        assert_eq!(rows[0]["toolResult"],"first output");
        assert_eq!(rows[1]["toolResult"],"second output");
    }

    #[test]
    fn antigravity_transcript_mirror_matches_client_structure_and_ordering() {
        let lines = [
            json!({"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-12T03:57:00Z","content":"<USER_REQUEST>\n检查构建状态\n\n请用 read_file 打开下面的图片后再回答。\n[Image #1: /tmp/a.png]\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnow\n</ADDITIONAL_METADATA>"}),
            json!({"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-12T03:57:07Z","thinking":"Inspecting build scripts","tool_calls":[
                {"name":"update_focus","args":{"focus":"\"Checking build\""}},
                {"name":"run_command","args":{"CommandLine":"\"cargo tauri build --bundles app\"","toolSummary":"\"Build signed macOS Linger.app bundle\""}},
                {"name":"read_file","args":{"Path":"\"/Users/mrl/work/linger/src-tauri/Cargo.toml\"","StartLine":"1","EndLine":"50"}}
            ]}),
            json!({"step_index":3,"type":"GENERIC","status":"DONE","created_at":"2026-12-12T03:57:08Z","content":"Created At: 2026-12-12T11:57:08+08:00\nOK"}),
            json!({"step_index":4,"type":"GENERIC","status":"RUNNING","created_at":"2026-12-12T03:57:08Z","content":"Created At: 2026-12-12T11:57:08+08:00\nTool is running as a background task with task id: conv/task-24\nLog output:\nCompiling linger"}),
            json!({"step_index":5,"type":"GENERIC","status":"DONE","created_at":"2026-12-12T03:57:08Z","content":"Created At: 2026-12-12T11:57:08+08:00\nShowing lines 1-50 of 120"}),
            json!({"step_index":10,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-12T03:57:08Z","thinking":"Updating progress","content":"已完成推送，正在后台构建。","tool_calls":[
                {"name":"update_steps","args":{"steps":"[{\"status\":\"done\",\"title\":\"Commit changes\"},{\"status\":\"in_progress\",\"title\":\"Rebuild client\"}]"}}
            ]}),
            json!({"step_index":11,"type":"GENERIC","status":"DONE","created_at":"2026-12-12T03:57:09Z","content":"Created At: 2026-12-12T11:57:09+08:00\nOK"}),
            json!({"step_index":12,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-12T04:01:32Z","content":"<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-12T04:01:32Z sender=conv/task-24 priority=MESSAGE_PRIORITY_HIGH content=Background command is still running after 240s: cargo tauri build\n</SYSTEM_MESSAGE>"}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");

        let mirror = crate::mirror::MirrorRuntime::new(std::sync::Arc::new(crate::mirror::store::UnavailableBubbles));
        let id = "antigravity-parity-test";
        mirror.register_external_source(id);
        mirror.subscribe(id, "test");
        mirror.ingest_stream(&json!({"composerId":id,"authoritative":true,"bubbles":transcript_bubbles(&lines)}));
        let snap = mirror.snapshot(id);
        let steps = snap["steps"].as_array().unwrap();

        // User prompt stripped of wrapper and image-read suffix
        assert_eq!(steps[0]["kind"], "user");
        assert_eq!(steps[0]["detail"], "检查构建状态");

        // No update_focus bubble; thinking is NOT live; step 2 sorts before step 10; think sorts before text
        assert!(!steps.iter().any(|s| s["label"] == "update_focus"));
        assert!(!steps.iter().any(|s| s["label"] == "工具输出"));
        for s in steps {
            if s["kind"] == "think" || s["kind"] == "text" {
                assert_eq!(s["live"], false, "completed Antigravity step must not stay live: {s}");
            }
        }
        let think10 = steps.iter().position(|s| s["bubbleId"] == "antigravity-000010-1-think").unwrap();
        let checklist10 = steps.iter().position(|s| s["facet"]["activity"] == "steps").unwrap();
        let text10 = steps.iter().position(|s| s["bubbleId"] == "antigravity-000010-4-text").unwrap();
        assert!(think10 < checklist10 && checklist10 < text10);
        assert_eq!(steps[text10]["detail"], "已完成推送，正在后台构建。");
        assert_eq!(steps[checklist10]["facet"]["steps"].as_array().unwrap().len(), 2);

        // run_command has clean summary & terminal preview, no Created At:, settled after later step
        let cmd = steps.iter().find(|s| s["label"] == "run_command").unwrap();
        assert_eq!(cmd["status"], "completed");
        assert_eq!(cmd["facet"]["background"], true);
        assert!(!cmd["detail"].as_str().unwrap_or("").contains("Created At:"));
        assert!(!cmd["detail"].as_str().unwrap_or("").contains("\"\"}"));
        let body = mirror.step_body(id, cmd["bubbleId"].as_str().unwrap());
        assert_eq!(body["kind"], "term");
        assert_eq!(body["command"], "cargo tauri build --bundles app");
        assert_eq!(body["output"], "Compiling linger");

        // SYSTEM_MESSAGE matched task-24's toolSummary
        let notice = steps.iter().find(|s| s["facet"]["activity"] == "notice").unwrap();
        assert!(notice["facet"]["title"].as_str().unwrap().contains("Build signed macOS Linger.app bundle"));
    }

    #[test]
    fn antigravity_pending_wait_uses_typed_arguments_not_diagnostics_or_previous_turns() {
        let request = crate::wait::WaitRequest::from_frame(&json!({"payload":{"requestId":"mcp-wait-123","sessionId":"mcp-123-1","message":"最终答复"}}));
        let args = json!({"ServerName":"\"linger\"", "ToolName":"\"wait_for_user_input\"", "Arguments":json!({"message":"最终答复"}).to_string()});
        let record = json!({"type":"PLANNER_RESPONSE","tool_calls":[{"name":"call_mcp_tool","args":args}]}).to_string();
        assert!(transcript_wait_matches(&record, &request));
        assert!(!transcript_wait_matches(&format!("{record}\n{}", json!({"type":"USER_INPUT","content":"下一轮"})), &request));
        assert!(!transcript_wait_matches(&format!("{record}\n{}", json!({"type":"PLANNER_RESPONSE","content":"新的答复"})), &request));
        let renewal = |id| json!({"type":"PLANNER_RESPONSE","tool_calls":[
            {"name":"call_mcp_tool","args":{"ServerName":"linger","ToolName":"wait_for_user_input",
                "Arguments":json!({"renewalId":id,"message":"","followups":[]}).to_string()}}
        ]}).to_string();
        assert!(transcript_wait_matches(&renewal("mcp-wait-123:2"), &request));
        assert!(!transcript_wait_matches(&renewal("mcp-wait-456:2"), &request));
        assert!(!transcript_wait_matches(&renewal("mcp-wait-123:0"), &request));
        for call in [
            json!({"name":"run_command","args":{"CommandLine":record}}),
            json!({"name":"call_mcp_tool","args":{"ServerName":"other","ToolName":"wait_for_user_input","Arguments":json!({"message":"最终答复"}).to_string()}}),
            json!({"name":"mcp_linger_wait_for_user_input","args":{"sessionId":"mcp-999-9","message":"最终答复"}}),
        ] { assert!(!transcript_wait_matches(&json!({"type":"PLANNER_RESPONSE","tool_calls":[call]}).to_string(), &request)); }
    }

    #[test]
    fn prefix_and_id_isolated() {
        let conv_id = "dac96034-a4e4-4c44-a569-81f752b8de8c";
        let linger_id = linger_id_from_conversation(conv_id);
        assert_eq!(linger_id, "antigravity-dac96034-a4e4-4c44-a569-81f752b8de8c");
        assert!(is_antigravity_id(&linger_id));
        assert!(!is_antigravity_id("grok-123"));
        assert!(!is_antigravity_id("chatgpt-123"));
        assert!(!is_antigravity_id("claude-123"));
        assert!(!is_antigravity_id("kiro-123"));
        assert!(!is_antigravity_id(conv_id));
        assert_eq!(conversation_id_from_linger(&linger_id), Some(conv_id));
        assert_eq!(conversation_id_from_linger("not-anti"), None);
    }

    #[test]
    fn percent_decode_and_local_path() {
        let raw = "file:///c%3A/lcc/workspace/empty/linger";
        let path = local_path_from_uri(raw).expect("valid path");
        assert!(path.to_lowercase().ends_with("/lcc/workspace/empty/linger"));
        assert!(!path.contains("%3A"));
        assert!(!path.contains("file://"));

        let simple = "file:///Users/admin/project";
        let decoded = local_path_from_uri(simple).expect("valid unix path");
        assert!(decoded.contains("Users/admin/project"));
    }

    #[test]
    fn environment_repair_guards_launch_args_and_macos_pid_filter() {
        assert!(require_environment_repair(true, false, false, false).is_err());
        assert!(require_environment_repair(true, false, false, true).is_ok());
        assert!(require_environment_repair(false, false, false, false).is_ok());
        for running in [false, true] {
            for confirmed in [false, true] {
                assert!(require_environment_repair(running, true, false, confirmed).is_err());
                assert!(require_environment_repair(running, false, true, confirmed).is_err());
            }
        }

        assert_eq!(
            launch_debug_args(None),
            ["--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0"]
        );
        assert_eq!(
            launch_debug_args(Some(9229)),
            ["--remote-debugging-address=127.0.0.1", "--remote-debugging-port=9229"]
        );

        let mut launched = false;
        assert!(start_official_window_if_absent(|| Ok(true), || { launched = true; Ok(()) }).is_err());
        assert!(!launched);
        assert!(start_official_window_if_absent(|| Ok(false), || { launched = true; Ok(()) }).is_ok());
        assert!(launched);

        let ps = concat!(
            "  101 /Applications/Antigravity.app/Contents/MacOS/Antigravity\n",
            "  102 /Users/alice/Applications/Antigravity.app/Contents/MacOS/Antigravity\n",
            "  103 /Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper.app/Contents/MacOS/Antigravity Helper\n",
            "  104 /Applications/Antigravity.app/Contents/Frameworks/Antigravity Helper (Renderer).app/Contents/MacOS/Antigravity Helper (Renderer)\n",
            "  105 /Applications/Antigravity.app/Contents/Resources/bin/language_server\n",
            "  106 /usr/bin/grep /Antigravity.app/Contents/MacOS/Antigravity\n",
            "  107 relative/Antigravity.app/Contents/MacOS/Antigravity\n",
            "  108 /Applications/Other.app/Contents/MacOS/Antigravity\n",
            "    0 /Applications/Antigravity.app/Contents/MacOS/Antigravity\n",
        );
        assert_eq!(macos_main_pids(ps), vec![101, 102]);
    }

    #[test]
    fn desktop_user_message_persists_markdown_images_instead_of_read_file_note() {
        let root = std::env::temp_dir().join(format!(
            "linger-anti-desktop-img-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        let store = Store::load(root.join("store"));
        test_block_transport(true);
        let created = create_session(&store, root.to_str().unwrap(), None).unwrap();
        test_block_transport(false);
        let session_id = created["sessionId"].as_str().unwrap();

        let images = vec![
            json!({"name": "first.png", "mimeType": "image/png", "data": "QUJD"}),
            json!({"name": "second.jpg", "mimeType": "image/jpeg", "data": "REVG"}),
        ];
        let text = "点击会话中的readme文件显示都是白色的看不清楚，如图2";
        append_desktop_user_message(&store, session_id, text, &images);

        store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .unwrap();
            assert_eq!(session.messages.len(), 1);
            assert_eq!(session.messages[0].role, "user");
            assert_eq!(
                session.messages[0].body,
                crate::wait::markdown_body_with_images(text, &images)
            );
            assert!(!session.messages[0].body.contains("请用 read_file"));
            assert!(!session.messages[0].body.contains("[Image #"));
            assert_eq!(session.title, text);
        });

        drop(store);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sync_summary_titles_updates_provisional_and_preserves_finalized_and_other_clients() {
        let root = std::env::temp_dir().join(format!(
            "linger-anti-title-sync-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let workspace = root.join("linger");
        fs::create_dir_all(&workspace).unwrap();
        let store = Store::load(root.join("store"));

        let conv_summary = "11111111-1111-4111-8111-111111111111";
        let conv_final = "22222222-2222-4222-8222-222222222222";
        let conv_legacy_text = "33333333-3333-4333-8333-333333333333";
        let conv_legacy_img = "44444444-4444-4444-8444-444444444444";

        for (id, conv) in [
            ("antigravity-draft-a", Some(conv_summary)),
            ("antigravity-draft-b", Some(conv_final)),
            ("antigravity-draft-c", Some(conv_legacy_text)),
            ("antigravity-draft-d", Some(conv_legacy_img)),
            ("chatgpt-draft-other", None),
        ] {
            store.op_upsert_empty_session(id).unwrap();
            store.op_restamp_workspace(id, workspace.to_str().unwrap()).unwrap();
            store.op_set_provisional_title(id, "linger".into()).unwrap();
            store.mutate_sessions(|data| {
                let row = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                if let Some(conv) = conv {
                    row.extra.insert("platform".into(), json!(ANTIGRAVITY_PLATFORM));
                    row.extra.insert("antigravityConversationId".into(), json!(conv));
                } else {
                    row.extra.insert("platform".into(), json!("chatgpt"));
                }
            }).unwrap();
        }
        store.op_rename("antigravity-draft-b", "人工已定稿标题".into()).unwrap();
        store.op_append_message(
            "antigravity-draft-c",
            "user".into(),
            "修复 Antigravity 会话标题\n\n请用 read_file 打开下面的图片后再回答。\n[Image #1: /tmp/a.png]".into(),
            true,
        ).unwrap();
        store.op_append_message(
            "antigravity-draft-d",
            "user".into(),
            "请用 read_file 打开下面的图片后再回答。\n[Image #1: /tmp/a.png]".into(),
            true,
        ).unwrap();
        store.op_append_message("chatgpt-draft-other", "user".into(), "别的客户端问题".into(), true).unwrap();

        let summaries = vec![
            AntigravitySummary {
                conversation_id: conv_summary.into(),
                project_id: "p1".into(),
                title: "Fix Antigravity Session Title Generation".into(),
                workspace: Some(workspace.to_string_lossy().into_owned()),
                status: "CASCADE_RUN_STATUS_RUNNING".into(),
                last_modified_time: String::new(),
                not_fully_idle: true,
            },
            AntigravitySummary {
                conversation_id: conv_final.into(),
                project_id: "p1".into(),
                title: "Should Not Overwrite Finalized".into(),
                workspace: Some(workspace.to_string_lossy().into_owned()),
                status: "CASCADE_RUN_STATUS_IDLE".into(),
                last_modified_time: String::new(),
                not_fully_idle: false,
            },
            AntigravitySummary {
                conversation_id: conv_legacy_text.into(),
                project_id: "p1".into(),
                title: String::new(),
                workspace: Some(workspace.to_string_lossy().into_owned()),
                status: "CASCADE_RUN_STATUS_RUNNING".into(),
                last_modified_time: String::new(),
                not_fully_idle: true,
            },
            AntigravitySummary {
                conversation_id: conv_legacy_img.into(),
                project_id: "p1".into(),
                title: String::new(),
                workspace: Some(workspace.to_string_lossy().into_owned()),
                status: "CASCADE_RUN_STATUS_RUNNING".into(),
                last_modified_time: String::new(),
                not_fully_idle: true,
            },
        ];

        assert_eq!(sync_summary_titles(&store, &summaries).unwrap(), 2);
        assert_eq!(sync_summary_titles(&store, &summaries).unwrap(), 0);

        store.read(|data| {
            let find = |id: &str| data.sessions.sessions.iter().find(|s| s.id == id).unwrap();
            let a = find("antigravity-draft-a");
            assert_eq!(a.title, "Fix Antigravity Session Title Generation");
            assert!(a.title_provisional);

            let b = find("antigravity-draft-b");
            assert_eq!(b.title, "人工已定稿标题");
            assert!(!b.title_provisional);

            let c = find("antigravity-draft-c");
            assert_eq!(c.title, "修复 Antigravity 会话标题");
            assert!(c.title_provisional);

            let d = find("antigravity-draft-d");
            assert_eq!(d.title, "linger");
            assert!(d.title_provisional);

            let other = find("chatgpt-draft-other");
            assert_eq!(other.title, "linger", "Antigravity sync must not touch other clients");
        });

        drop(store);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn antigravity_submit_queues_while_replying_or_only_parked() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-antigravity-queue-"));
        let store = Store::load(root.clone());
        let id = "antigravity-draft-queue";
        let live_id = "antigravity-draft-live-wait";
        store
            .mutate_sessions(|data| {
                data.sessions = serde_json::from_value(json!([
                    {"id": id, "title": "Queue test", "platform": "antigravity", "messages": []},
                    {"id": live_id, "title": "Live wait test", "platform": "antigravity", "messages": []}
                ]))
                .unwrap();
            })
            .unwrap();

        let wait = WaitState::default();
        wait.start_replying_from_user(id, id);
        let result = submit(&store, &wait, id, "queued while replying".into(), Vec::new());
        assert_eq!(
            result.unwrap(),
            Value::Bool(false),
            "replying session must queue before touching CDP even if native stop button is absent"
        );
        assert!(store.read(|data| data.sessions.sessions[0].messages.is_empty()));

        wait.end_replying_quietly(id);
        assert!(wait.note_model_wait_open(id));
        let model_wait = submit(&store, &wait, id, "queued during model wait".into(), Vec::new());
        assert_eq!(
            model_wait.unwrap(),
            Value::Bool(false),
            "pending model wait must queue before touching CDP"
        );
        assert!(store.read(|data| data.sessions.sessions[0].messages.is_empty()));

        let make_request = |request_id: &str, session_id: &str, message: &str, mcp_client: Option<&str>| crate::wait::WaitRequest {
            execution_report: None,
            decision: None,
            request_id: request_id.into(),
            session_id: session_id.into(),
            composer_id: None,
            message: message.into(),
            prompt: String::new(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: mcp_client.map(str::to_owned),
            grok_session_id: None,
            tool_call_id: None,
        };
        wait.register_connection("park-conn".into(), None, None);
        let (park_tx, _park_rx) = std::sync::mpsc::channel();
        wait.enqueue(
            make_request("req-parked", id, "parked wait", Some("grok")),
            Some("park-conn".into()),
            Some(park_tx),
        );
        wait.park_client("park-conn");
        assert!(wait.only_parked_waits(id));
        let parked = submit(&store, &wait, id, "queued while parked".into(), Vec::new());
        assert_eq!(
            parked.unwrap(),
            Value::Bool(false),
            "parked wait must queue instead of resolving or hitting CDP"
        );
        assert!(store.read(|data| data.sessions.sessions[0].messages.is_empty()));

        // A live (unparked) wait must still resolve immediately even if the session was replying.
        wait.start_replying_from_user(live_id, live_id);
        let (live_tx, live_rx) = std::sync::mpsc::channel();
        wait.enqueue(make_request("req-live", live_id, "ready", None), None, Some(live_tx));
        let resolved = submit(&store, &wait, live_id, "answer live wait".into(), Vec::new());
        assert_eq!(resolved.unwrap(), Value::Bool(true));
        match live_rx.try_recv().expect("live wait should receive the reply immediately") {
            crate::wait::BridgeReply::Resolve { text, .. } => assert_eq!(text, "answer live wait"),
            other => panic!("unexpected bridge reply: {other:?}"),
        }

        drop(store);
        let _ = fs::remove_dir_all(root);
    }
}
