use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::capabilities::{detect_engine, engine_label, session_is_silent_chatgpt, session_workspace};
use super::types::*;
use crate::store::{Session, Store};

const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 800;
const MAX_ACTIVITY_PER_TURN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    pub role: String,
    pub body: String,
    pub activities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedTranscript {
    pub source_kind: String,
    pub used_native: bool,
    pub markdown: String,
    pub sha256: String,
    pub segment_count: usize,
    pub char_count: usize,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// 剥离客户端脚手架/system 提示并脱敏密钥与内联 base64 图片。
pub fn sanitize_text(raw: &str) -> String {
    let mut text = raw.replace("\r\n", "\n");
    for (open, close) in [
        ("<user_info>", "</user_info>"),
        ("<system_instruction>", "</system_instruction>"),
        ("<system-reminder>", "</system-reminder>"),
        ("<environment_context>", "</environment_context>"),
        ("<permissions instructions>", "</permissions instructions>"),
        ("<INSTRUCTIONS>", "</INSTRUCTIONS>"),
        ("<collaboration_mode>", "</collaboration_mode>"),
    ] {
        text = strip_tagged_blocks(&text, open, close);
    }
    text = strip_pem_blocks(&text);
    text = strip_inline_data_images(&text);

    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[linger] This wait was auto-bound to Linger tab")
            || trimmed.starts_with("Pass sessionId:")
        {
            continue;
        }
        lines.push(redact_secrets_in_line(line));
    }
    let joined = lines.join("\n");
    collapse_blank_lines(&joined)
}

fn strip_tagged_blocks(input: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        if let Some(end) = after_open.find(close) {
            rest = &after_open[end + close.len()..];
        } else {
            // 未闭合的脚手架块不再吞掉后续全部正文，只摘掉标签本身。
            rest = after_open;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn strip_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_pem = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY") {
            in_pem = true;
            out.push_str("[REDACTED PRIVATE KEY]\n");
            continue;
        }
        if in_pem {
            if trimmed.starts_with("-----END ") && trimmed.contains("PRIVATE KEY") {
                in_pem = false;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn strip_inline_data_images(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("data:image/") {
        let before = &rest[..idx];
        let tail = &rest[idx..];
        let Some(base64_pos) = tail.find(";base64,") else {
            out.push_str(&rest[..idx + 11]);
            rest = &rest[idx + 11..];
            continue;
        };
        if base64_pos > 40 {
            out.push_str(&rest[..idx + 11]);
            rest = &rest[idx + 11..];
            continue;
        }
        let data_start = base64_pos + 8;
        let data_len = tail[data_start..]
            .bytes()
            .take_while(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_')
            })
            .count();
        out.push_str(before);
        out.push_str("[图片附件已省略]");
        rest = &tail[data_start + data_len..];
    }
    out.push_str(rest);
    out
}

fn redact_secrets_in_line(line: &str) -> String {
    let mut out = line.to_string();
    // 1. Bearer <token>
    out = redact_after_prefix(&out, "Bearer ", 18);
    // 2. 常见 API Token 前缀
    for prefix in [
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIza",
        "xoxb-",
        "xoxp-",
        "AKIA",
    ] {
        out = redact_token_prefix(&out, prefix, 16);
    }
    // 3. 环境变量赋值形式（如 OPENAI_API_KEY=...）
    for env_key in [
        "OPENAI_API_KEY=",
        "ANTHROPIC_API_KEY=",
        "ANTHROPIC_AUTH_TOKEN=",
        "GROK_API_KEY=",
        "XAI_API_KEY=",
        "GEMINI_API_KEY=",
        "AWS_SECRET_ACCESS_KEY=",
    ] {
        out = redact_after_prefix(&out, env_key, 10);
    }
    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn redact_after_prefix(input: &str, prefix: &str, min_len: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos + prefix.len()]);
        let tail = &rest[pos + prefix.len()..];
        let quote = tail.as_bytes().first().copied().filter(|c| matches!(c, b'"' | b'\''));
        let value_tail = if quote.is_some() { &tail[1..] } else { tail };
        let token_len = value_tail.bytes().take_while(|b| is_token_char(*b)).count();
        if token_len >= min_len && !value_tail.starts_with("[REDACTED") {
            if let Some(q) = quote {
                out.push(q as char);
            }
            out.push_str("[REDACTED]");
            let skip = if quote.is_some() { 1 + token_len } else { token_len };
            rest = &tail[skip..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn redact_token_prefix(input: &str, prefix: &str, min_total_len: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        let prev_ok = pos == 0
            || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric()
                && rest.as_bytes()[pos - 1] != b'_';
        let tail = &rest[pos..];
        let token_len = tail.bytes().take_while(|b| is_token_char(*b)).count();
        if prev_ok && token_len >= min_total_len {
            out.push_str(&rest[..pos]);
            out.push_str("[REDACTED]");
            rest = &tail[token_len..];
        } else {
            out.push_str(&rest[..pos + prefix.len()]);
            rest = &rest[pos + prefix.len()..];
        }
    }
    out.push_str(rest);
    out
}

fn collapse_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut blank_run = 0usize;
    for line in input.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 2 {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            out.push_str(line);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

fn clip(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn current_git_branch(workspace: Option<&str>) -> Option<String> {
    let ws = workspace.map(str::trim).filter(|s| !s.is_empty())?;
    if !Path::new(ws).is_dir() {
        return None;
    }
    let mut cmd = crate::commands::no_window_command("git");
    cmd.args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(ws)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!branch.is_empty() && branch != "HEAD").then_some(branch)
}

fn detect_model(session: &Session) -> Option<String> {
    session
        .extra
        .get("preferredModel")
        .or_else(|| session.extra.get("model"))
        .or_else(|| session.extra.get("modelName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn push_entry(entries: &mut Vec<TranscriptEntry>, role: &str, raw_body: &str, activities: Vec<String>) {
    let body = sanitize_text(raw_body);
    let clean_activities: Vec<String> = activities
        .into_iter()
        .map(|a| clip(&redact_secrets_in_line(&a), 200))
        .filter(|a| !a.trim().is_empty())
        .take(MAX_ACTIVITY_PER_TURN)
        .collect();
    if body.is_empty() && clean_activities.is_empty() {
        return;
    }
    if entries.len() >= MAX_ENTRIES {
        return;
    }
    entries.push(TranscriptEntry {
        role: role.to_string(),
        body,
        activities: clean_activities,
    });
}

// ---------------------------------------------------------------------------
// 1. Cursor SQLite 原生气泡读取
// ---------------------------------------------------------------------------

pub fn read_cursor_sqlite_from(db_path: &Path, composer_id: &str) -> Result<Vec<TranscriptEntry>> {
    if !db_path.is_file() {
        return Err("Cursor state.vscdb 不存在".into());
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("打开 Cursor 库失败: {e}"))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(3));
    let lo = format!("bubbleId:{composer_id}:");
    let hi = format!("bubbleId:{composer_id};");
    let mut stmt = conn
        .prepare(
            "SELECT value FROM cursorDiskKV
             WHERE key >= ?1 AND key < ?2 AND json_valid(value)
             ORDER BY COALESCE(json_extract(value, '$.createdAt'), ''), rowid ASC",
        )
        .map_err(|e| format!("查询 Cursor 气泡失败: {e}"))?;
    let rows = stmt
        .query_map([&lo, &hi], |row| row.get::<_, String>(0))
        .map_err(|e| format!("读取 Cursor 气泡失败: {e}"))?;

    let mut entries = Vec::new();
    let mut pending_activities = Vec::new();
    let mut bytes_seen = 0usize;
    for row in rows {
        let raw = match row {
            Ok(v) => v,
            Err(_) => continue,
        };
        bytes_seen = bytes_seen.saturating_add(raw.len());
        if bytes_seen > MAX_TRANSCRIPT_BYTES * 4 {
            break;
        }
        let Ok(bubble) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let kind = bubble.get("type").and_then(Value::as_i64).unwrap_or(0);
        if kind == 1 {
            if !pending_activities.is_empty() {
                push_entry(&mut entries, "assistant", "", std::mem::take(&mut pending_activities));
            }
            if let Some(text) = bubble.get("text").and_then(Value::as_str) {
                let cleaned = crate::mirror::model::user_text(text).unwrap_or_else(|| text.to_string());
                push_entry(&mut entries, "user", &cleaned, Vec::new());
            }
        } else if kind == 2 {
            if let Some(tool) = bubble.get("toolFormerData").and_then(Value::as_object) {
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let status = tool
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("done");
                if !name.contains("wait_for_user_input") && pending_activities.len() < MAX_ACTIVITY_PER_TURN {
                    pending_activities.push(format!("[工具] {name} ({status})"));
                }
                continue;
            }
            if bubble.get("capabilityType").is_some() && !bubble["capabilityType"].is_null() {
                continue;
            }
            if let Some(text) = bubble.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    push_entry(
                        &mut entries,
                        "assistant",
                        text,
                        std::mem::take(&mut pending_activities),
                    );
                }
            }
        }
    }
    if !pending_activities.is_empty() {
        push_entry(&mut entries, "assistant", "", pending_activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 2. ChatGPT / Codex Rollout JSONL 读取（绝不读 raw_content 或加密推理）
// ---------------------------------------------------------------------------

fn extract_blocks_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    let Some(blocks) = value.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "text" | "Text" | "input_text" | "output_text" | "") {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if !t.trim().is_empty() {
                    parts.push(t);
                }
            }
        }
    }
    parts.join("\n")
}

pub fn read_chatgpt_rollout_from(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).map_err(|e| format!("打开 ChatGPT rollout 失败: {e}"))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut activities = Vec::new();
    let mut bytes_seen = 0usize;

    for line in reader.lines() {
        let Ok(line) = line else { break };
        bytes_seen = bytes_seen.saturating_add(line.len());
        if bytes_seen > MAX_TRANSCRIPT_BYTES * 4 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let rec_type = record.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = &record["payload"];

        if rec_type == "event_msg" {
            let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match ptype {
                "user_message" => {
                    if !activities.is_empty() {
                        push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
                    }
                    let msg = payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    push_entry(&mut entries, "user", msg, Vec::new());
                }
                "agent_message" => {
                    let msg = payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    push_entry(&mut entries, "assistant", msg, std::mem::take(&mut activities));
                }
                "item_completed" => {
                    let item = &payload["item"];
                    match item.get("type").and_then(Value::as_str).unwrap_or("") {
                        "UserMessage" => {
                            if !activities.is_empty() {
                                push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
                            }
                            let text = extract_blocks_text(&item["content"]);
                            push_entry(&mut entries, "user", &text, Vec::new());
                        }
                        "AgentMessage" => {
                            let text = extract_blocks_text(&item["content"]);
                            push_entry(&mut entries, "assistant", &text, std::mem::take(&mut activities));
                        }
                        "CommandExecution" => {
                            let cmd = item["command"]
                                .as_str()
                                .or_else(|| item["parsed_cmd"].as_str())
                                .unwrap_or("command");
                            if activities.len() < MAX_ACTIVITY_PER_TURN {
                                activities.push(format!("[命令] {}", clip(cmd, 120)));
                            }
                        }
                        "FileChange" => {
                            let path_label = item["path"].as_str().unwrap_or("file");
                            if activities.len() < MAX_ACTIVITY_PER_TURN {
                                activities.push(format!("[文件变更] {}", clip(path_label, 120)));
                            }
                        }
                        "McpToolCall" => {
                            let tool_name = item["tool"]
                                .as_str()
                                .or_else(|| item["name"].as_str())
                                .unwrap_or("mcp_tool");
                            if !tool_name.contains("wait_for_user_input")
                                && activities.len() < MAX_ACTIVITY_PER_TURN
                            {
                                activities.push(format!("[工具] {tool_name}"));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        } else if rec_type == "response_item" {
            let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
            if ptype == "message" {
                let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
                if matches!(role, "user" | "assistant") {
                    let text = extract_blocks_text(&payload["content"]);
                    if role == "user" && !activities.is_empty() {
                        push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
                    }
                    let act = if role == "assistant" {
                        std::mem::take(&mut activities)
                    } else {
                        Vec::new()
                    };
                    // 避免与 event_msg 的同文重复
                    if entries.last().is_none_or(|last| last.role != role || last.body != sanitize_text(&text)) {
                        push_entry(&mut entries, role, &text, act);
                    }
                }
            } else if ptype == "function_call" {
                let name = payload.get("name").and_then(Value::as_str).unwrap_or("tool");
                if !name.contains("wait_for_user_input") && activities.len() < MAX_ACTIVITY_PER_TURN {
                    activities.push(format!("[工具] {name}"));
                }
            }
        }
    }
    if !activities.is_empty() {
        push_entry(&mut entries, "assistant", "", activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 3. Antigravity 原生 JSONL 读取
// ---------------------------------------------------------------------------

pub fn read_antigravity_jsonl_from(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).map_err(|e| format!("打开 Antigravity 日志失败: {e}"))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut activities = Vec::new();
    let mut bytes_seen = 0usize;

    for line in reader.lines() {
        let Ok(line) = line else { break };
        bytes_seen = bytes_seen.saturating_add(line.len());
        if bytes_seen > MAX_TRANSCRIPT_BYTES * 4 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "USER_INPUT" => {
                if !activities.is_empty() {
                    push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
                }
                let content = record.get("content").and_then(Value::as_str).unwrap_or("");
                push_entry(&mut entries, "user", content, Vec::new());
            }
            "PLANNER_RESPONSE" => {
                if let Some(calls) = record.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let name = call
                            .get("name")
                            .or_else(|| call.get("tool_name"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool");
                        if !name.contains("wait_for_user_input")
                            && activities.len() < MAX_ACTIVITY_PER_TURN
                        {
                            activities.push(format!("[工具] {name}"));
                        }
                    }
                }
                let content = record.get("content").and_then(Value::as_str).unwrap_or("");
                if !content.trim().is_empty() {
                    push_entry(&mut entries, "assistant", content, std::mem::take(&mut activities));
                }
            }
            _ => {}
        }
    }
    if !activities.is_empty() {
        push_entry(&mut entries, "assistant", "", activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 4. Grok CLI updates.jsonl 读取
// ---------------------------------------------------------------------------

pub fn read_grok_updates_from(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).map_err(|e| format!("打开 Grok updates.jsonl 失败: {e}"))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut current_role: Option<String> = None;
    let mut current_text = String::new();
    let mut activities = Vec::new();
    let mut bytes_seen = 0usize;

    let flush = |entries: &mut Vec<TranscriptEntry>,
                 role: &mut Option<String>,
                 text: &mut String,
                 acts: &mut Vec<String>| {
        if let Some(r) = role.take() {
            let body = std::mem::take(text);
            let a = if r == "assistant" {
                std::mem::take(acts)
            } else {
                Vec::new()
            };
            push_entry(entries, &r, &body, a);
        }
    };

    for line in reader.lines() {
        let Ok(line) = line else { break };
        bytes_seen = bytes_seen.saturating_add(line.len());
        if bytes_seen > MAX_TRANSCRIPT_BYTES * 4 {
            break;
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let update = value
            .get("params")
            .and_then(|p| p.get("update"))
            .unwrap_or(&Value::Null);
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "user_message_chunk" => {
                if current_role.as_deref() != Some("user") {
                    flush(&mut entries, &mut current_role, &mut current_text, &mut activities);
                    current_role = Some("user".into());
                }
                if let Some(chunk) = update["content"]["text"].as_str() {
                    current_text.push_str(chunk);
                }
            }
            "agent_message_chunk" => {
                if current_role.as_deref() != Some("assistant") {
                    flush(&mut entries, &mut current_role, &mut current_text, &mut activities);
                    current_role = Some("assistant".into());
                }
                if let Some(chunk) = update["content"]["text"].as_str() {
                    current_text.push_str(chunk);
                }
            }
            "tool_call" => {
                let title = update["title"]
                    .as_str()
                    .or_else(|| update["kind"].as_str())
                    .unwrap_or("tool");
                if !title.contains("wait_for_user_input") && activities.len() < MAX_ACTIVITY_PER_TURN
                {
                    activities.push(format!("[工具] {}", clip(title, 120)));
                }
            }
            _ => {}
        }
    }
    flush(&mut entries, &mut current_role, &mut current_text, &mut activities);
    if !activities.is_empty() {
        push_entry(&mut entries, "assistant", "", activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 5. Claude Code JSONL 读取
// ---------------------------------------------------------------------------

pub fn find_claude_jsonl(session: &Session) -> Option<PathBuf> {
    let claude_id = session
        .extra
        .get("acpSessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| session.id.strip_prefix("claude-"))?;
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let projects = PathBuf::from(home).join(".claude").join("projects");
    let target_name = format!("{claude_id}.jsonl");
    let entries = fs::read_dir(projects).ok()?;
    for dir in entries.flatten() {
        let candidate = dir.path().join(&target_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn read_claude_jsonl_from(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).map_err(|e| format!("打开 Claude 会话记录失败: {e}"))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut activities = Vec::new();
    let mut bytes_seen = 0usize;

    for line in reader.lines() {
        let Ok(line) = line else { break };
        bytes_seen = bytes_seen.saturating_add(line.len());
        if bytes_seen > MAX_TRANSCRIPT_BYTES * 4 {
            break;
        }
        let Ok(record) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "user" | "assistant") {
            continue;
        }
        let content = &record["message"]["content"];
        let mut text_parts = Vec::new();
        if let Some(s) = content.as_str() {
            text_parts.push(s.to_string());
        } else if let Some(blocks) = content.as_array() {
            for block in blocks {
                match block.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                text_parts.push(t.to_string());
                            }
                        }
                    }
                    "tool_use" => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                        if !name.contains("wait_for_user_input")
                            && activities.len() < MAX_ACTIVITY_PER_TURN
                        {
                            activities.push(format!("[工具] {name}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        let body = text_parts.join("\n");
        if kind == "user" {
            if !activities.is_empty() {
                push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
            }
            push_entry(&mut entries, "user", &body, Vec::new());
        } else {
            push_entry(&mut entries, "assistant", &body, std::mem::take(&mut activities));
        }
    }
    if !activities.is_empty() {
        push_entry(&mut entries, "assistant", "", activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 6. Grok Bot 原生 CDP 日志读取
// ---------------------------------------------------------------------------

fn read_grok_bot_native(store: &Store, session_id: &str) -> Result<Vec<TranscriptEntry>> {
    let snapshot = crate::platforms::grok_bot::workflow_transcript(store, session_id)?;
    let mut entries = Vec::new();
    let mut activities = Vec::new();
    for msg in snapshot.messages {
        if msg.is_activity {
            if activities.len() < MAX_ACTIVITY_PER_TURN && !msg.text.trim().is_empty() {
                activities.push(format!("[活动] {}", clip(&msg.text, 160)));
            }
            continue;
        }
        let role = if msg.role == "user" { "user" } else { "assistant" };
        if role == "user" && !activities.is_empty() {
            push_entry(&mut entries, "assistant", "", std::mem::take(&mut activities));
        }
        let acts = if role == "assistant" {
            std::mem::take(&mut activities)
        } else {
            Vec::new()
        };
        push_entry(&mut entries, role, &msg.text, acts);
    }
    if !activities.is_empty() {
        push_entry(&mut entries, "assistant", "", activities);
    }
    Ok(entries)
}

// ---------------------------------------------------------------------------
// 7. Linger 本地消息回退读取
// ---------------------------------------------------------------------------

pub fn read_local_messages(session: &Session) -> Vec<TranscriptEntry> {
    let mut entries = Vec::new();
    for msg in &session.messages {
        let role = match msg.role.as_str() {
            "user" => "user",
            "assistant" => "assistant",
            "system" => "system",
            other => other,
        };
        push_entry(&mut entries, role, &msg.body, Vec::new());
    }
    entries
}

/// 快速判断当前源会话是否有可读的原生记录文件（不扫描大文件）。
pub fn has_native_transcript_hint(store: &Store, session: &Session) -> bool {
    let engine = detect_engine(session);
    match engine {
        "cursor" => {
            crate::cursor_identity::looks_like_composer_id(&session.id)
                && crate::mirror::store::SqliteBubbles::default_path()
                    .is_some_and(|p| p.is_file())
        }
        "chatgpt" => crate::platforms::chatgpt_workspaces::rollout_path(store, &session.id)
            .is_some_and(|p| p.is_file()),
        "antigravity" => crate::platforms::antigravity_desktop::conversation_id_from_linger(&session.id)
            .and_then(crate::platforms::antigravity_desktop::transcript_path)
            .is_some_and(|p| p.is_file()),
        "grok" => session
            .extra
            .get("grokSessionId")
            .and_then(Value::as_str)
            .or_else(|| session.id.strip_prefix("grok-"))
            .and_then(crate::platforms::grok_file::find_updates)
            .is_some(),
        "claude" => find_claude_jsonl(session).is_some(),
        "grok-bot" => session
            .extra
            .get(crate::platforms::grok_bot::EXTRA_BOT_AGENT_ID)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()),
        _ => false,
    }
}

/// 按模式导出统一 Markdown 上下文。`NativeArchive` 优先读原生记录，失败或为空时自动回退本地消息。
pub fn export_session_markdown(
    store: &Store,
    session: &Session,
    mode: HandoffMode,
) -> Result<ExportedTranscript> {
    let engine = detect_engine(session);
    let mut source_kind = "Linger 本地消息".to_string();
    let mut used_native = false;

    let mut entries = if mode == HandoffMode::NativeArchive {
        let native_attempt: Option<(&str, Result<Vec<TranscriptEntry>>)> = match engine {
            "cursor" if crate::cursor_identity::looks_like_composer_id(&session.id) => {
                crate::mirror::store::SqliteBubbles::default_path().map(|db| {
                    ("Cursor 原生对话库", read_cursor_sqlite_from(&db, &session.id))
                })
            }
            "chatgpt" => crate::platforms::chatgpt_workspaces::rollout_path(store, &session.id)
                .map(|path| ("ChatGPT 原生 Rollout 记录", read_chatgpt_rollout_from(&path))),
            "antigravity" => crate::platforms::antigravity_desktop::conversation_id_from_linger(&session.id)
                .and_then(crate::platforms::antigravity_desktop::transcript_path)
                .map(|path| ("Antigravity 原生日志", read_antigravity_jsonl_from(&path))),
            "grok" => session
                .extra
                .get("grokSessionId")
                .and_then(Value::as_str)
                .or_else(|| session.id.strip_prefix("grok-"))
                .and_then(crate::platforms::grok_file::find_updates)
                .map(|path| ("Grok CLI 原生更新日志", read_grok_updates_from(&path))),
            "claude" => find_claude_jsonl(session)
                .map(|path| ("Claude Code 原生日志", read_claude_jsonl_from(&path))),
            "grok-bot" => Some(("Grok Bot 原生会话日志", read_grok_bot_native(store, &session.id))),
            _ => None,
        };
        match native_attempt {
            Some((label, Ok(rows))) if !rows.is_empty() => {
                source_kind = label.to_string();
                used_native = true;
                rows
            }
            Some((label, Err(err))) => {
                eprintln!("[handoff] native transcript fallback ({label}): {err}");
                Vec::new()
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    if entries.is_empty() {
        entries = read_local_messages(session);
        source_kind = "Linger 本地消息".into();
        used_native = false;
    }

    if entries.is_empty() {
        return Err("当前会话没有可导出的消息内容".into());
    }

    Ok(format_markdown(session, &entries, &source_kind, used_native))
}

pub fn format_markdown(
    session: &Session,
    entries: &[TranscriptEntry],
    source_kind: &str,
    used_native: bool,
) -> ExportedTranscript {
    let engine = detect_engine(session);
    let label = engine_label(engine, session_is_silent_chatgpt(session));
    let workspace = session_workspace(session);
    let branch = current_git_branch(workspace.as_deref());
    let model = detect_model(session);
    let now_ms = crate::store::now_ms();

    let mut body = String::new();
    for (idx, entry) in entries.iter().enumerate() {
        let role_title = match entry.role.as_str() {
            "user" => "User",
            "assistant" => "Assistant",
            "system" => "System",
            other => other,
        };
        body.push_str(&format!("## {}. {role_title}\n\n", idx + 1));
        if !entry.activities.is_empty() {
            body.push_str("### 工具与执行摘要\n");
            for act in &entry.activities {
                body.push_str("- ");
                body.push_str(act);
                body.push('\n');
            }
            body.push('\n');
        }
        if !entry.body.is_empty() {
            body.push_str(&entry.body);
            body.push_str("\n\n");
        }
    }

    let content_hash = sha256_hex(body.as_bytes());
    let mut markdown = String::with_capacity(body.len() + 512);
    markdown.push_str("# Linger 会话上下文存档\n\n");
    markdown.push_str(&format!("- 源客户端：{label} (`{engine}`)\n"));
    markdown.push_str(&format!("- 源会话标题：{}\n", session.title.trim()));
    markdown.push_str(&format!("- 模型：{}\n", model.as_deref().unwrap_or("未知")));
    markdown.push_str(&format!(
        "- 工作区：{}\n",
        workspace.as_deref().unwrap_or("未绑定")
    ));
    markdown.push_str(&format!(
        "- 分支：{}\n",
        branch.as_deref().unwrap_or("未识别")
    ));
    markdown.push_str(&format!("- 导出时间戳 (ms)：{now_ms}\n"));
    markdown.push_str(&format!("- 数据来源：{source_kind}\n"));
    markdown.push_str(&format!("- 对话段数：{}\n", entries.len()));
    markdown.push_str(&format!("- 正文 SHA-256：`{content_hash}`\n\n---\n\n"));
    markdown.push_str(&body);

    let final_sha = sha256_hex(markdown.as_bytes());
    let char_count = markdown.chars().count();
    ExportedTranscript {
        source_kind: source_kind.to_string(),
        used_native,
        markdown,
        sha256: final_sha,
        segment_count: entries.len(),
        char_count,
    }
}

pub fn sanitize_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "session".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

pub fn archive_file_name(mode: HandoffMode, title: &str, handoff_id: &str) -> String {
    let prefix = match mode {
        HandoffMode::ContextFileSummarize => "Linger-摘要",
        HandoffMode::NativeArchive => "Linger-归档",
        HandoffMode::ContextFile => "Linger-导出",
    };
    let short_id: String = handoff_id.chars().rev().take(8).collect::<String>().chars().rev().collect();
    // Reserve space for the identifier and extension before truncating the title.
    let budget = 60 - prefix.chars().count() - short_id.chars().count() - 5;
    let title: String = sanitize_file_name(title).chars().take(budget).collect();
    format!("{prefix}-{title}-{short_id}.md")
}

pub fn write_markdown_file(dir: &Path, file_name: &str, content: &str) -> Result<(String, String)> {
    fs::create_dir_all(dir).map_err(|e| format!("创建导出目录失败 {}: {e}", dir.display()))?;
    use std::io::{ErrorKind, Write};
    let name = sanitize_file_name(file_name);
    let stem = name.strip_suffix(".md").unwrap_or(&name);
    let mut path = dir.join(&name);
    let mut suffix = 1;
    loop {
        match fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(content.as_bytes()).and_then(|_| file.sync_all()) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(format!("写入交接文件失败 {}: {e}", path.display()));
                }
                break;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists && suffix < 1000 => {
                path = dir.join(format!("{stem}-{suffix}.md"));
                suffix += 1;
            }
            Err(e) => return Err(format!("创建交接文件失败 {}: {e}", path.display())),
        }
    }
    let sha = sha256_hex(content.as_bytes());
    let normalized = super::capabilities::normalize_path_str(&path.to_string_lossy());
    Ok((normalized, sha))
}
