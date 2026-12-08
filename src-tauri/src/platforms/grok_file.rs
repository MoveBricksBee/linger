//! 把本机 Grok CLI 的 `updates.jsonl` 收成过程镜像能吃的 `session/update`。
//!
//! Linger 自己拉起的 `grok agent` 走 ACP 标准输出，不经过这里。外部 CLI 的会话
//! 在侧栏里是 `mcp-…`，过程写在 `%USERPROFILE%\.grok\sessions\<cwd>\<id>\updates.jsonl`。

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct FileCursor {
    pub grok_session_id: String,
    pub path: Option<PathBuf>,
    pub offset: u64,
    pub partial: Vec<u8>,
}

impl FileCursor {
    pub fn empty() -> Self {
        Self {
            grok_session_id: String::new(),
            path: None,
            offset: 0,
            partial: Vec::new(),
        }
    }

    /// 读出自上次之后新到的完整行。半行留在 `partial`，下次拼上。
    pub fn pull(&mut self) -> Vec<(i64, Value)> {
        let Some(path) = self.path.clone() else {
            return Vec::new();
        };
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(_) => return Vec::new(),
        };
        let len = match file.metadata() {
            Ok(meta) => meta.len(),
            Err(_) => return Vec::new(),
        };
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        self.offset = len;
        let mut data = std::mem::take(&mut self.partial);
        data.extend(buf);
        let Some(split) = data.iter().rposition(|byte| *byte == b'\n') else {
            self.partial = data;
            return Vec::new();
        };
        let split = split + 1;
        self.partial = data[split..].to_vec();
        let text = String::from_utf8_lossy(&data[..split]);
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if value.get("method").and_then(Value::as_str) != Some("session/update") {
                continue;
            }
            let Some(params) = value.get("params").cloned() else {
                continue;
            };
            out.push((event_ms(&value), params));
        }
        out
    }
}

pub fn sessions_root() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let root = PathBuf::from(home).join(".grok").join("sessions");
    root.is_dir().then_some(root)
}

pub fn find_updates(grok_session_id: &str) -> Option<PathBuf> {
    find_updates_in(&sessions_root()?, grok_session_id)
}

pub fn find_updates_in(root: &Path, grok_session_id: &str) -> Option<PathBuf> {
    let candidate = session_dir_in(root, grok_session_id)?.join("updates.jsonl");
    candidate.is_file().then_some(candidate)
}

/// 磁盘上这份会话当初用的 cwd。`session/load` 必须原样带上：
/// `C:/proj` 和 `C:\proj` 在 Grok 里是两个目录，写错就加载失败。
pub fn session_cwd(grok_session_id: &str) -> Option<String> {
    session_cwd_in(&sessions_root()?, grok_session_id)
}

pub fn session_cwd_in(root: &Path, grok_session_id: &str) -> Option<String> {
    summary_cwd(&session_dir_in(root, grok_session_id)?)
}

/// 磁盘上这份会话的 `summary.json`。显示模型时以这里的 `current_model_id` 为准。
pub fn session_summary(grok_session_id: &str) -> Option<Value> {
    session_summary_in(&sessions_root()?, grok_session_id)
}

pub fn session_summary_in(root: &Path, grok_session_id: &str) -> Option<Value> {
    let dir = session_dir_in(root, grok_session_id)?;
    let text = fs::read_to_string(dir.join("summary.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// 把模型和推理档位写进已有的 `summary.json`，其它字段原样留下。
///
/// 没有这份会话目录时返回 `Ok(false)`。目录在、但摘要读不出或写不进去时返回错误。
pub fn write_session_model(
    grok_session_id: &str,
    model: &str,
    effort: &str,
) -> Result<bool, String> {
    let Some(root) = sessions_root() else {
        return Ok(false);
    };
    write_session_model_in(&root, grok_session_id, model, effort)
}

pub fn write_session_model_in(
    root: &Path,
    grok_session_id: &str,
    model: &str,
    effort: &str,
) -> Result<bool, String> {
    let Some(dir) = session_dir_in(root, grok_session_id) else {
        return Ok(false);
    };
    let path = dir.join("summary.json");
    if !path.is_file() {
        return Ok(false);
    }
    let model = model.trim();
    if model.is_empty() {
        return Err("还没有可以切换的模型".into());
    }
    let effort = effort.trim();
    let text = fs::read_to_string(&path).map_err(|err| format!("读会话摘要失败: {err}"))?;
    let mut value: Value =
        serde_json::from_str(&text).map_err(|err| format!("会话摘要不是 JSON: {err}"))?;
    if value.as_object().is_none() {
        return Err("会话摘要不是对象".into());
    }
    let same = value.get("current_model_id").and_then(Value::as_str) == Some(model)
        && value.get("reasoning_effort").and_then(Value::as_str) == Some(effort);
    if same {
        return Ok(true);
    }
    let updated = match patch_summary_model(&text, model, effort) {
        Some(patched) => patched,
        None => {
            let obj = value.as_object_mut().expect("object");
            obj.insert("current_model_id".into(), Value::String(model.to_string()));
            obj.insert("reasoning_effort".into(), Value::String(effort.to_string()));
            let mut pretty = serde_json::to_string_pretty(&value).map_err(|err| err.to_string())?;
            pretty.push('\n');
            pretty
        }
    };
    write_replacing(&path, &updated)?;
    Ok(true)
}

/// 只换两个字符串字段，保留原来的键顺序和其余内容。对不上时交给调用方整份重写。
fn patch_summary_model(text: &str, model: &str, effort: &str) -> Option<String> {
    let with_model = replace_json_string_value(text, "current_model_id", model)?;
    replace_json_string_value(&with_model, "reasoning_effort", effort)
}

fn replace_json_string_value(text: &str, key: &str, value: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'"' {
            index += 1;
            continue;
        }
        let end = json_string_end(text, index)?;
        let raw = &text[index + 1..end - 1];
        if raw == key {
            let mut cursor = end;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if bytes.get(cursor) == Some(&b':') {
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if bytes.get(cursor) == Some(&b'"') {
                    let value_end = json_string_end(text, cursor)?;
                    let encoded = serde_json::to_string(value).ok()?;
                    let mut out = String::with_capacity(text.len() + encoded.len());
                    out.push_str(&text[..cursor]);
                    out.push_str(&encoded);
                    out.push_str(&text[value_end..]);
                    return Some(out);
                }
            }
        }
        index = end;
    }
    None
}

fn json_string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if bytes.get(index + 1) == Some(&b'u') {
                index += 6;
            } else {
                index += 2;
            }
            continue;
        }
        if bytes[index] == b'"' {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

fn write_replacing(path: &Path, body: &str) -> Result<(), String> {
    let tmp = path.with_extension("json.linger-tmp");
    fs::write(&tmp, body).map_err(|err| format!("写会话摘要失败: {err}"))?;
    if fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    fs::copy(&tmp, path).map_err(|err| format!("替换会话摘要失败: {err}"))?;
    let _ = fs::remove_file(&tmp);
    Ok(())
}

/// `plan_mode.json` 的 state 是 Pending 或 Active 时，这条会话已经在计划模式。
/// `session/set_mode` 的 `plan` 会再进一次；已经在里面就不要重发。
pub fn plan_mode_engaged(grok_session_id: &str) -> bool {
    let Some(root) = sessions_root() else {
        return false;
    };
    let Some(dir) = session_dir_in(&root, grok_session_id) else {
        return false;
    };
    let Ok(text) = fs::read_to_string(dir.join("plan_mode.json")) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    matches!(
        value.get("state").and_then(Value::as_str),
        Some("Pending" | "Active")
    )
}

fn session_dir_in(root: &Path, grok_session_id: &str) -> Option<PathBuf> {
    let id = grok_session_id.trim();
    if id.is_empty() || id.contains(['/', '\\']) {
        return None;
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path().join(id);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

/// 没有显式 id 时，在 `cwd` 下找一份对得上的会话。
///
/// 等待正文的前一段能在 `updates.jsonl` 尾巴里找到，就用那一份。对不上时，
/// 只有一个最近十分钟还在写的会话才猜它；两个都在写就不猜。
pub fn resolve(cwd: Option<&str>, hint: &str) -> Option<String> {
    resolve_in(&sessions_root()?, cwd, hint)
}

pub fn resolve_in(root: &Path, cwd: Option<&str>, hint: &str) -> Option<String> {
    let hint = hint.trim();
    let mut matches: Vec<Candidate> = Vec::new();
    let workspaces = fs::read_dir(root).ok()?;
    for workspace in workspaces.flatten() {
        let workspace_path = workspace.path();
        if !workspace_path.is_dir() {
            continue;
        }
        let sessions = match fs::read_dir(&workspace_path) {
            Ok(sessions) => sessions,
            Err(_) => continue,
        };
        for session in sessions.flatten() {
            let dir = session.path();
            if !dir.is_dir() {
                continue;
            }
            let updates = dir.join("updates.jsonl");
            if !updates.is_file() {
                continue;
            }
            if is_subagent(&dir) {
                continue;
            }
            if let Some(cwd) = cwd {
                if !cwd_matches(&dir, &workspace_path, cwd) {
                    continue;
                }
            }
            let modified = fs::metadata(&updates).and_then(|meta| meta.modified()).ok();
            let id = session.file_name().to_string_lossy().into_owned();
            matches.push(Candidate {
                id,
                updates,
                modified,
            });
        }
    }
    if matches.is_empty() {
        return None;
    }
    if hint.len() >= 12 {
        let hinted: Vec<&Candidate> = matches
            .iter()
            .filter(|item| tail_contains(&item.updates, hint))
            .collect();
        if let Some(best) = newest(hinted) {
            return Some(best.id.clone());
        }
    }
    let now = SystemTime::now();
    let recent: Vec<&Candidate> = matches
        .iter()
        .filter(|item| recently(&item.modified, now))
        .collect();
    if recent.len() == 1 {
        return Some(recent[0].id.clone());
    }
    None
}

/// 从 `chat_history.jsonl` 取出用户的开场提问。
///
/// 文件前面还有 system、`<user_info>` 和 system reminder，那些也是 `type: user`。
/// 真人那句带 `<user_query>`，并且有 `prompt_index`。取最小的 `prompt_index`；
/// 一份旧记录没有这个字段时，用文件里第一段非空的 `<user_query>`。
pub fn opening_user_prompt(grok_session_id: &str) -> Option<String> {
    let root = sessions_root()?;
    let dir = session_dir_in(&root, grok_session_id)?;
    let text = fs::read_to_string(dir.join("chat_history.jsonl")).ok()?;
    opening_user_text(&text)
}

pub fn opening_user_text(jsonl: &str) -> Option<String> {
    let mut indexed: Option<(i64, String)> = None;
    let mut first_unindexed = None;
    for line in jsonl.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains("<user_query>") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(query) = user_query_body(&content_text(&value)) else {
            continue;
        };
        match value.get("prompt_index").and_then(Value::as_i64) {
            Some(0) => return Some(query),
            Some(index) => {
                let replace = match &indexed {
                    None => true,
                    Some((best, _)) => index < *best,
                };
                if replace {
                    indexed = Some((index, query));
                }
            }
            None if first_unindexed.is_none() => first_unindexed = Some(query),
            None => {}
        }
    }
    indexed.map(|(_, text)| text).or(first_unindexed)
}

fn content_text(value: &Value) -> String {
    let Some(content) = value.get("content") else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(parts) = content.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for part in parts {
        let Some(text) = part.get("text").and_then(Value::as_str) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(text);
    }
    out
}

fn user_query_body(text: &str) -> Option<String> {
    let mut rest = text;
    let mut parts = Vec::new();
    while let Some(start) = rest.find("<user_query>") {
        let after = &rest[start + "<user_query>".len()..];
        let Some(end) = after.find("</user_query>") else {
            break;
        };
        let inner = after[..end].trim();
        if !inner.is_empty() {
            parts.push(inner.to_string());
        }
        rest = &after[end + "</user_query>".len()..];
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// 等待正文取第一行有字的前 48 个字，用来对 `updates.jsonl`。
pub fn hint_slice(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    line.chars().take(48).collect()
}

struct Candidate {
    id: String,
    updates: PathBuf,
    modified: Option<SystemTime>,
}

fn newest<'a>(items: Vec<&'a Candidate>) -> Option<&'a Candidate> {
    items.into_iter().max_by(|a, b| {
        a.modified
            .unwrap_or(SystemTime::UNIX_EPOCH)
            .cmp(&b.modified.unwrap_or(SystemTime::UNIX_EPOCH))
    })
}

fn recently(modified: &Option<SystemTime>, now: SystemTime) -> bool {
    let Some(modified) = modified else {
        return false;
    };
    now.duration_since(*modified)
        .map(|age| age < Duration::from_secs(10 * 60))
        .unwrap_or(false)
}

fn is_subagent(dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(dir.join("summary.json")) else {
        return false;
    };
    text.contains("\"session_kind\": \"subagent\"")
        || text.contains("\"session_kind\":\"subagent\"")
}

fn cwd_matches(session_dir: &Path, workspace_dir: &Path, cwd: &str) -> bool {
    let want = norm_path(cwd);
    if summary_cwd(session_dir).is_some_and(|got| norm_path(&got) == want) {
        return true;
    }
    let name = workspace_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    norm_path(&percent_decode(&name)) == want
}

fn summary_cwd(session_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(session_dir.join("summary.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .pointer("/info/cwd")
        .or_else(|| value.get("cwd"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn tail_contains(path: &Path, hint: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let start = meta.len().saturating_sub(262_144);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return false;
    }
    String::from_utf8_lossy(&buf).contains(hint)
}

fn norm_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""),
                16,
            ) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `session/update` 的 params 上的事件时间。ACP 标准输出和 `updates.jsonl` 都是这份。
/// 没有这个字段就返回 `None`，调用方再用收到那一行的时刻。
pub(crate) fn params_event_ms(params: &Value) -> Option<i64> {
    params
        .pointer("/_meta/agentTimestampMs")
        .and_then(Value::as_i64)
        .or_else(|| {
            params
                .pointer("/update/_meta/agentTimestampMs")
                .and_then(Value::as_i64)
        })
}

fn event_ms(line: &Value) -> i64 {
    if let Some(params) = line.get("params") {
        if let Some(ms) = params_event_ms(params) {
            return ms;
        }
    }
    if let Some(stamp) = line.get("timestamp").and_then(Value::as_i64) {
        return if stamp > 1_000_000_000_000 {
            stamp
        } else {
            stamp.saturating_mul(1000)
        };
    }
    crate::store::now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn touch(dir: &Path, id: &str, cwd: &str, body: &str) -> PathBuf {
        let session = dir.join(id);
        fs::create_dir_all(&session).unwrap();
        fs::write(
            session.join("summary.json"),
            format!(
                r#"{{"info":{{"cwd":{cwd}}}}}"#,
                cwd = serde_json::to_string(cwd).unwrap()
            ),
        )
        .unwrap();
        let updates = session.join("updates.jsonl");
        fs::write(&updates, body).unwrap();
        updates
    }

    #[test]
    fn opening_user_text_skips_injected_turns_and_keeps_the_first_prompt() {
        let jsonl = r#"
{"type":"system","content":"denoted within the <user_query> tag"}
{"type":"user","content":[{"type":"text","text":"<user_info>\nOS Version: windows\n</user_info>"}]}
{"type":"user","content":[{"type":"text","text":"<system-reminder>\nskills\n</system-reminder>"}],"synthetic_reason":"system_reminder"}
{"type":"user","content":[{"type":"text","text":"<user_query>\n第二句\n</user_query>"}],"prompt_index":1}
{"type":"user","content":[{"type":"text","text":"<user_query>\n重编并重启\n</user_query>"}],"prompt_index":0}
{"type":"assistant","content":"好"}
"#;
        assert_eq!(opening_user_text(jsonl).as_deref(), Some("重编并重启"));

        let legacy = r#"{"type":"user","content":"<user_query>只有这一句</user_query>"}"#;
        assert_eq!(opening_user_text(legacy).as_deref(), Some("只有这一句"));
        assert_eq!(
            opening_user_text(r#"{"type":"user","content":"没有提问标签"}"#),
            None
        );
        let empty =
            r#"{"type":"user","content":[{"type":"text","text":"<user_query>  </user_query>"}]}"#;
        assert_eq!(opening_user_text(empty), None);
    }

    #[test]
    fn event_ms_reads_params_meta_before_the_file_timestamp() {
        let ms: i64 = 1_790_732_894_541;
        let line = serde_json::json!({
            "timestamp": 1790732910,
            "params": {
                "_meta": { "agentTimestampMs": ms },
                "update": { "sessionUpdate": "agent_thought_chunk" }
            }
        });
        assert_eq!(event_ms(&line), ms);
        let seconds = serde_json::json!({ "timestamp": 1790732910 });
        assert_eq!(event_ms(&seconds), 1790732910 * 1000);
    }

    #[test]
    fn explicit_id_finds_updates_under_any_workspace_dir() {
        let root = std::env::temp_dir().join(format!("linger-grok-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("C%3A%5Cproj");
        touch(&workspace, "sess-1", "C:\\proj", "");
        let found = find_updates_in(&root, "sess-1").expect("found");
        assert!(found.ends_with("updates.jsonl"));
        assert!(find_updates_in(&root, "../sess-1").is_none());
        assert_eq!(
            session_cwd_in(&root, "sess-1").as_deref(),
            Some("C:\\proj"),
            "load 要用 summary 里的原 cwd，不能拿目录名反解"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hint_picks_the_session_whose_tail_contains_the_wait_text() {
        let root = std::env::temp_dir().join(format!("linger-grok-hint-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("encoded");
        touch(
            &workspace,
            "old",
            "C:/proj",
            "{\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"text\":\"别的对话\"}}}}\n",
        );
        touch(
            &workspace,
            "now",
            "C:/proj",
            "{\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"text\":\"提交并push当前代码\"}}}}\n",
        );
        let id = resolve_in(&root, Some("C:/proj"), "提交并push当前代码").expect("match");
        assert_eq!(id, "now");
        assert!(resolve_in(&root, Some("C:/other"), "提交并push当前代码").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn two_recent_sessions_without_a_hint_match_are_not_guessed() {
        let root = std::env::temp_dir().join(format!("linger-grok-ambig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("encoded");
        touch(&workspace, "a", "C:/proj", "{}\n");
        touch(&workspace, "b", "C:/proj", "{}\n");
        assert!(resolve_in(&root, Some("C:/proj"), "").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_session_model_keeps_the_other_summary_fields() {
        let root = std::env::temp_dir().join(format!("linger-grok-model-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let workspace = root.join("encoded");
        touch(&workspace, "sess-model", "C:\\proj", "");
        let summary = workspace.join("sess-model").join("summary.json");
        fs::write(
            &summary,
            "{\n  \"info\": {\"id\": \"sess-model\", \"cwd\": \"C:\\\\proj\"},\n  \"keep_me\": \"yes\",\n  \"current_model_id\": \"grok-4.7\",\n  \"reasoning_effort\": \"xhigh\"\n}\n",
        )
        .unwrap();
        assert!(write_session_model_in(&root, "sess-model", "grok-4.5", "high").unwrap());
        let text = fs::read_to_string(&summary).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["current_model_id"], "grok-4.5");
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(value["keep_me"], "yes");
        assert_eq!(value["info"]["cwd"], "C:\\proj");
        assert!(text.contains("\"keep_me\": \"yes\""));
        assert!(!write_session_model_in(&root, "../sess-model", "grok-4.6", "low").unwrap());
        assert!(!write_session_model_in(&root, "missing", "grok-4.6", "low").unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pull_resumes_after_a_partial_line() {
        let dir = std::env::temp_dir().join(format!("linger-grok-pull-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        let mut cursor = FileCursor {
            grok_session_id: "s".into(),
            path: Some(path.clone()),
            offset: 0,
            partial: Vec::new(),
        };
        fs::write(
            &path,
            "{\"method\":\"session/update\",\"timestamp\":10,\"params\":{\"update\":{\"sessionUpdate\":\"agent_thought_chunk\",\"content\":{\"text\":\"先\"}}}}\n{\"method\":\"session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"agent_thought_chunk\"",
        )
        .unwrap();
        let first = cursor.pull();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, 10_000);
        assert!(cursor.pull().is_empty(), "半行不该被解析");
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(",\"content\":{\"text\":\"看\"}}}}\n".as_bytes())
            .unwrap();
        let second = cursor.pull();
        assert_eq!(second.len(), 1);
        assert_eq!(
            second[0].1["update"]["content"]["text"].as_str(),
            Some("看")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
