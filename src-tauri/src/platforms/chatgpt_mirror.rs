//! Visible execution records from the exact bound Codex rollout. No encrypted
//! reasoning or raw reasoning content is read or displayed.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::mirror::MirrorRuntime;
use crate::store::Store;
use serde_json::{json, Value};
use tauri::{Emitter, Manager};

mod archive;
pub use archive::query as archive_query;

pub(super) fn forget_history(store: &crate::store::Store, session: &str, thread: &str) {
    archive::forget(store, session, thread);
    readers().lock().unwrap().remove(session);
    super::chatgpt_desktop::forget_page_steps(session);
}

pub(super) fn retire_live(app: &tauri::AppHandle, session: &str) {
    if let Some(runtime) = app.try_state::<Arc<MirrorRuntime>>() {
        runtime.forget(session);
    }
    let reset = json!({"composerId":session,"order":[],"steps":[],"totalSteps":0,"reset":true,"retired":true});
    let _ = app.emit("mirror:steps", &reset);
    if let Some(mobile) = app.try_state::<crate::mobile::MobileState>() {
        mobile.retire_mirror(session, &reset);
    }
}

const READ_LIMIT: u64 = 4 * 1024 * 1024;
const RETAIN: usize = 400;
static STARTED: AtomicBool = AtomicBool::new(false);

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

// Preserve the interpreter separately from the submitted script. Offsets use
// Unicode characters, matching the archive pagination contract.
fn command_shell(item: &Value) -> Option<&str> {
    item["shell"].as_str().or_else(|| item["command"].as_array()?.first()?.as_str())
}

fn command_script(item: &Value) -> Option<(&str, usize)> {
    let parts = item["command"].as_array()?;
    let launcher = parts.first()?.as_str()?.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let launcher = launcher.strip_suffix(".exe").unwrap_or(&launcher);
    let flags: &[&str] = match launcher {
        "powershell" | "pwsh" => &["-command", "-c"],
        "cmd" => &["/c", "/k"],
        "bash" | "sh" | "zsh" | "dash" | "ksh" | "fish" => &["-c", "-lc", "-ic", "-lic"],
        _ => return None,
    };
    let flag = parts.iter().position(|part| part.as_str().is_some_and(|s| flags.contains(&s.to_ascii_lowercase().as_str())))?;
    let script = parts.get(flag + 1)?.as_str()?;
    let offset = parts[..=flag].iter().filter_map(Value::as_str).map(|s| s.chars().count() + 1).sum();
    Some((script, offset))
}

fn visible_text(value: &Value) -> String {
    visible_text_preview(value).0
}

fn append_visible(text: &str, output: &mut String, remaining: &mut usize) -> bool {
    let mut chars = text.chars();
    for c in chars.by_ref().take(*remaining) {
        output.push(c);
        *remaining -= 1;
    }
    chars.next().is_some()
}

fn visible_text_preview(value: &Value) -> (String, bool) {
    if value.is_object() {
        return visible_text_preview(&value["content"]);
    }
    let mut output = String::new();
    let mut remaining = 32_000;
    if let Some(text) = value.as_str() {
        let truncated = append_visible(text, &mut output, &mut remaining);
        return (output, truncated);
    }
    let mut first = true;
    if let Some(blocks) = value.as_array() {
        for block in blocks {
            if !matches!(
                block["type"].as_str(),
                Some("Text" | "text" | "input_text" | "output_text")
            ) {
                continue;
            }
            let Some(text) = block["text"].as_str() else {
                continue;
            };
            if (!first && append_visible("\n", &mut output, &mut remaining))
                || append_visible(text, &mut output, &mut remaining)
            {
                return (output, true);
            }
            first = false;
        }
    }
    (output, false)
}

fn status(value: &Value) -> &'static str {
    if value["isError"] == true || value["result"]["isError"] == true || !value["error"].is_null() {
        return "error";
    }
    match value["status"].as_str().unwrap_or("") {
        "failed" | "error" => "error",
        "cancelled" | "canceled" | "declined" => "cancelled",
        "in_progress" | "inProgress" | "running" | "pending" => "loading",
        _ if value["exit_code"].as_i64().is_some_and(|code| code != 0) => "error",
        _ => "completed",
    }
}

fn wait_tool(name: &str) -> bool {
    let name = name.rsplit(['.', ':']).next().unwrap_or(name);
    matches!(name, "sleep" | "wait_for_user_input") || name.ends_with("__wait_for_user_input")
}

fn wait_only_script(script: &str) -> bool {
    let mut found = false;
    // Treat every tools reference conservatively, including aliases, destructuring
    // and computed access. Only direct references to known waits may be hidden.
    for (at, _) in script.match_indices("tools") {
        let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
        if script[..at].chars().next_back().is_some_and(identifier)
            || script[at + 5..].chars().next().is_some_and(identifier)
        {
            continue;
        }
        let Some(tail) = script[at + 5..].trim_start().strip_prefix('.') else {
            return false;
        };
        let tail = tail.trim_start();
        let end = tail
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(tail.len());
        if !wait_tool(&tail[..end]) || !tail[end..].trim_start().starts_with('(') {
            return false;
        }
        found = true;
    }
    found
}

fn tool(id: String, at: &str, name: &str, arg: &str, output: &str, state: &str) -> Value {
    let command_truncated = arg.chars().nth(16_000).is_some();
    let output_truncated = output.chars().nth(32_000).is_some();
    let mut bubble = json!({"bubbleId":id,"type":2,"text":"","createdAt":at,
        "tool":{"name":name,"status":state,"arg":clip(arg,16_000),
            "display":{"type":"chatgpt","activity":match name {
                "exec" | "wait" => "bridge",
                "run_terminal_command_v2" => "command",
                _ => "tool",
            },"command":clip(arg,16_000)},
            "preview":{"kind":"term","command":clip(arg,16_000),"output":clip(output,32_000),
                "commandTruncated":command_truncated,"outputTruncated":output_truncated,
                "truncated":command_truncated || output_truncated}},
        "toolResult":clip(output,32_000)});
    if name.rsplit('.').next() == Some("view_image") {
        let parsed=serde_json::from_str::<Value>(arg).ok();
        let path=parsed.as_ref().and_then(|args|args["path"].as_str()).unwrap_or(arg);
        bubble["tool"]["display"]["view"]=json!("image");
        bubble["tool"]["display"]["fullPath"]=json!(path);
        bubble["tool"]["display"]["path"]=json!(path);
    }
    bubble
}

fn resolve_image_path(bubble: &mut Value, cwd: &str) {
    if bubble["tool"]["display"]["view"] != "image" { return; }
    let Some(raw) = bubble["tool"]["display"]["fullPath"].as_str() else { return; };
    // Native events use file URLs (including encoded spaces/Unicode), while
    // function calls may use OS paths or paths relative to a file-URL cwd.
    let path = crate::artifacts::local_path(raw).unwrap_or_else(|| {
        crate::artifacts::local_path(cwd).unwrap_or_else(|| PathBuf::from(cwd)).join(raw)
    });
    bubble["tool"]["display"]["fullPath"] = json!(path.to_string_lossy());
}

fn artifact_bubble(id: &str, at: &str, text: &str) -> Value {
    json!({"bubbleId":id,"type":2,"text":text,"createdAt":at,"live":false,
        "display":{"type":"chatgpt","activity":"text","totalChars":text.chars().count()}})
}

// These are completed activity notifications, not the child's running state.
// In particular, kind=started arrives inside item_completed in native logs.
fn subagent_summary(item: &Value) -> String {
    let action = match item["kind"].as_str().unwrap_or("") {
        "started" => "已启动子代理",
        "interacted" => "已与子代理交互",
        "completed" => "子代理已完成",
        "interrupted" => "子代理已中断",
        _ => "子代理活动",
    };
    let mut parts = vec![action.to_owned()];
    for key in ["agent_path", "model", "reasoning_effort"] {
        if let Some(value) = item[key].as_str().filter(|s| !s.is_empty()) {
            parts.push(value.to_owned());
        }
    }
    parts.join(" · ")
}

fn collab_summary(item: &Value) -> String {
    let name = item["tool"].as_str().unwrap_or("");
    let action = match name {
        "spawn_agent" => "启动子代理",
        "send_input" => "向子代理发送消息",
        "resume_agent" => "恢复子代理",
        "wait" => "等待子代理",
        "close_agent" => "关闭子代理",
        "" => "子代理协作",
        _ => name,
    };
    let mut parts = vec![action];
    parts.extend(item["receiver_thread_ids"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).filter(|id| !id.is_empty()));
    parts.join(" · ")
}

fn collab_body(item: &Value) -> String {
    let mut parts = vec![collab_summary(item)];
    // Export only the collaboration call's published fields, including each
    // agent's public status/message. Do not serialize arbitrary nested payloads.
    for (key, label) in [("tool", "工具"), ("status", "状态"),
        ("sender_thread_id", "发起会话"), ("prompt", "消息")] {
        if let Some(value) = item[key].as_str().filter(|value| !value.is_empty()) {
            parts.push(format!("{label}：{value}"));
        }
    }
    if let Some(agents) = item["agents_states"].as_object() {
        for (id, agent) in agents {
            parts.push(format!("子代理：{id}"));
            for (key, label) in [("status", "状态"), ("message", "消息")] {
                if let Some(value) = agent[key].as_str().filter(|value| !value.is_empty()) {
                    parts.push(format!("{label}：{value}"));
                }
            }
        }
    }
    parts.join("\n\n")
}

fn file_diff(change: &Value) -> String {
    if let Some(diff) = change["unified_diff"].as_str() { return diff.to_owned(); }
    let Some(content) = change["content"].as_str() else { return String::new(); };
    let deleted = change["type"] == "delete";
    let count = content.lines().count();
    let mut diff = if deleted { format!("@@ -1,{count} +0,0 @@\n") }
        else { format!("@@ -0,0 +1,{count} @@\n") };
    for line in content.lines() {
        diff.push(if deleted {'-'}else{'+'}); diff.push_str(line); diff.push('\n');
    }
    diff
}

struct Reader {
    path: PathBuf,
    cwd: String,
    thread: String,
    turn: String,
    supplement_revision:String,
    offset: u64,
    pending: Vec<u8>,
    bubbles: BTreeMap<String, Value>,
    calls: HashMap<String, String>,
}

impl Reader {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            cwd: String::new(),
            thread: String::new(),
            turn: String::new(),
            supplement_revision:String::new(),
            offset: 0,
            pending: Vec::new(),
            bubbles: BTreeMap::new(),
            calls: HashMap::new(),
        }
    }

    fn record(&mut self, record: &Value) {
        let payload = &record["payload"];
        if matches!(record["type"].as_str(), Some("session_meta" | "turn_context")) {
            if let Some(cwd) = payload["cwd"].as_str() { self.cwd = cwd.to_owned(); }
        }
        if record["type"]=="session_meta"{if let Some(id)=payload["id"].as_str(){self.thread=id.into();}}
        if record["type"]=="turn_context" || (record["type"]=="event_msg" && payload["type"]=="task_started"){
            if let Some(id)=payload["turn_id"].as_str(){self.turn=id.into();}
        }
        let at = record["timestamp"]
            .as_str()
            .unwrap_or("1970-01-01T00:00:00.000Z");
        if record["type"] == "response_item" {
            match payload["type"].as_str().unwrap_or("") {
                "function_call" | "custom_tool_call" => {
                    let name = payload["name"].as_str().unwrap_or("工具");
                    let arg = payload["input"]
                        .as_str()
                        .or_else(|| payload["arguments"].as_str())
                        .unwrap_or("");
                    // Arguments may mention Linger while doing real work (for example
                    // searching source or a mixed exec batch). Filter tool identities,
                    // never an entire script because it contains a wait tool's name.
                    if wait_tool(name) || (name == "exec" && wait_only_script(arg)) {
                        return;
                    }
                    let Some(call) = payload["call_id"].as_str() else {
                        return;
                    };
                    let id = format!("codex-call-{call}");
                    self.calls.insert(call.into(), id.clone());
                    self.bubbles
                        .entry(id.clone())
                        .or_insert_with(|| {
                            let mut bubble = tool(id, at, name, arg, "", "loading");
                            resolve_image_path(&mut bubble, &self.cwd);
                            bubble
                        });
                }
                "function_call_output" | "custom_tool_call_output" => {
                    let Some(id) = payload["call_id"]
                        .as_str()
                        .and_then(|call| self.calls.get(call))
                    else {
                        return;
                    };
                    let output_id = format!("codex-output-{id}");
                    let links = crate::artifacts::output_links(&payload["output"]);
                    if let Some(bubble) = self.bubbles.get_mut(id) {
                        let (output, truncated) = visible_text_preview(&payload["output"]);
                        bubble["tool"]["status"] = json!(status(&payload["output"]));
                        bubble["tool"]["preview"]["output"] = json!(output);
                        bubble["tool"]["preview"]["outputTruncated"] = json!(truncated);
                        bubble["tool"]["preview"]["truncated"] = json!(
                            truncated || bubble["tool"]["preview"]["commandTruncated"] == true
                        );
                        bubble["toolResult"] = json!(output);
                    }
                    if !links.is_empty() {
                        self.bubbles.insert(output_id.clone(), artifact_bubble(&output_id,at,&links));
                    }
                }
                _ => {} // Explicitly excludes all reasoning payloads.
            }
            return;
        }
        if record["type"] != "event_msg" {
            return;
        }
        if matches!(
            payload["type"].as_str(),
            Some("task_complete" | "task_aborted" | "turn_aborted")
        ) {
            for bubble in self.bubbles.values_mut() {
                if bubble["tool"]["status"] == "loading" {
                    bubble["tool"]["status"] = json!(if payload["type"] != "task_complete" {
                        "cancelled"
                    } else {
                        "completed"
                    });
                }
            }
            return;
        }
        if !matches!(
            payload["type"].as_str(),
            Some("item_completed" | "item_started")
        ) {
            return;
        }
        let item = &payload["item"];
        let state = if payload["type"] == "item_started" {
            "loading"
        } else {
            status(item)
        };
        let Some(raw_id) = item["id"].as_str() else {
            return;
        };
        let id = format!("codex-item-{raw_id}");
        let bubble = match item["type"].as_str().unwrap_or("") {
            "CollabAgentToolCall" => {
                let mut bubble = tool(id, at, "子代理协作", &collab_summary(item), "", state);
                bubble["tool"]["display"]["activity"] = json!("subagent");
                bubble
            }
            "SubAgentActivity" => {
                let mut bubble = tool(id, at, "子代理活动", &subagent_summary(item), "", state);
                bubble["tool"]["display"]["activity"] = json!("subagent");
                bubble
            }
            "AgentMessage" | "Plan" => {
                let plan = item["type"] == "Plan";
                let content = &item[if plan { "text" } else { "content" }];
                let text = crate::artifacts::enrich(&visible_text(content));
                if text.is_empty() {
                    return;
                }
                let total_chars = crate::artifacts::enrich(&archive::full_text(content)).chars().count();
                json!({"bubbleId":id,"type":2,"text":text,"createdAt":at,
                    "display":{"type":"chatgpt","activity":"text","totalChars":total_chars,
                        "sourceTurnId":payload["turn_id"],"sourceItemId":raw_id,
                        "phase":if plan {json!("plan")} else {item["phase"].clone()}},
                    "live":state == "loading"})
            }
            "Extension" if item["kind"] == "image_gen.generation" && state == "completed" => {
                let Some(url) = item["result"].as_str().and_then(|raw|
                    crate::artifacts::publish_base64(raw, "image/png", &format!("{raw_id}.png"))) else { return; };
                artifact_bubble(&id,at,&format!("[生成图片]({url})"))
            }
            "CommandExecution" => {
                let command = item["command"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        item["command"].as_array().map(|parts| {
                            parts
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                    })
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or_else(|| {
                        item["parsed_cmd"]
                            .as_array()
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(|row| row["cmd"].as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default()
                    });
                let mut bubble = tool(
                    id,
                    at,
                    "run_terminal_command_v2",
                    &command,
                    item["aggregated_output"].as_str().unwrap_or(""),
                    state,
                );
                bubble["tool"]["preview"]["exitCode"] = item["exit_code"].clone();
                // Status headers use metadata, while preview/output stays lazy.
                // Keep the actual code and whether the complete output is empty
                // so presentation can distinguish a plain rg no-match result.
                bubble["tool"]["display"]["exitCode"] = item["exit_code"].clone();
                bubble["tool"]["display"]["outputEmpty"] = json!(item["aggregated_output"]
                    .as_str().is_some_and(|output| output.trim().is_empty()));
                // The desktop labels the submitted command, without its shell
                // launcher. Keep the original invocation in the expandable body.
                if let Some((script, _)) = command_script(item) {
                    bubble["tool"]["display"]["command"] = json!(clip(script,16_000));
                }
                if let Some(shell) = command_shell(item) {
                    bubble["tool"]["display"]["shell"] = json!(shell);
                }
                bubble
            }
            "FileChange" => {
                let mut paths = Vec::new();
                let mut files = Vec::new();
                let mut lines = Vec::new();
                let mut total = 0;
                if let Some(changes) = item["changes"].as_object() {
                    for (path, change) in changes {
                        paths.push(path.as_str());
                        let op = match change["type"].as_str().or_else(|| change["kind"].as_str()).unwrap_or("update") {
                            "add" | "create" => "write",
                            "delete" | "remove" => "delete",
                            _ => "edit",
                        };
                        let target = change["move_path"].as_str().unwrap_or(path);
                        let full_path = if target.starts_with('/') || target.starts_with('\\')
                            || target.as_bytes().get(1) == Some(&b':') || self.cwd.is_empty() {
                            target.to_owned()
                        } else { format!("{}/{}", self.cwd.trim_end_matches(['/', '\\']), target) };
                        let diff = file_diff(change);
                        let hunk_diff = diff.find("@@").map(|at| &diff[at..]).unwrap_or(&diff);
                        files.push(json!({"path":target,"fullPath":full_path,"changePath":path,"op":op,
                            "added":hunk_diff.lines().filter(|l| l.starts_with('+')).count(),
                            "removed":hunk_diff.lines().filter(|l| l.starts_with('-')).count()}));
                        lines.push(json!({"t":" ","n":Value::Null,"s":clip(path,500)}));
                        let mut in_hunk=false;
                        for line in diff.lines() {
                            if line.starts_with("@@"){in_hunk=true;}
                            total += 1;
                            if lines.len() >= 1000 {
                                continue;
                            }
                            let (kind, text) = match line.chars().next() {
                                Some('+') if in_hunk || !line.starts_with("+++") => ("+", &line[1..]),
                                Some('-') if in_hunk || !line.starts_with("---") => ("-", &line[1..]),
                                _ => (" ", line),
                            };
                            lines.push(json!({"t":kind,"n":Value::Null,"s":clip(text,1000)}));
                        }
                    }
                }
                let mut bubble = tool(
                    id,
                    at,
                    "edit_file",
                    &paths.join("\n"),
                    item["stdout"].as_str().unwrap_or(""),
                    state,
                );
                bubble["tool"]["preview"] =
                    json!({"kind":"diff","lines":lines,"total":total,"truncated":total>1000});
                bubble["tool"]["display"]["activity"] = json!("file");
                bubble["tool"]["display"]["files"] = json!(files);
                bubble["tool"]["display"]["sourceThreadId"]=json!(self.thread);
                bubble["tool"]["display"]["sourceTurnId"]=json!(self.turn);
                bubble["tool"]["display"]["sourceItemId"]=json!(raw_id);
                bubble
            }
            "McpToolCall" => {
                if wait_tool(item["tool"].as_str().unwrap_or("")) {
                    return;
                }
                let links = crate::artifacts::output_links(&item["result"]);
                if !links.is_empty() {
                    let output_id = format!("codex-output-{id}");
                    self.bubbles.insert(output_id.clone(), artifact_bubble(&output_id,at,&links));
                }
                let name = format!(
                    "{}.{}",
                    item["server"].as_str().unwrap_or("MCP"),
                    item["tool"].as_str().unwrap_or("工具")
                );
                let (output, truncated) = visible_text_preview(&item["result"]["content"]);
                let mut bubble = tool(
                    id,
                    at,
                    &name,
                    &item["arguments"].to_string(),
                    &output,
                    state,
                );
                bubble["tool"]["preview"]["outputTruncated"] = json!(truncated);
                bubble["tool"]["preview"]["truncated"] =
                    json!(truncated || bubble["tool"]["preview"]["commandTruncated"] == true);
                bubble
            }
            "ImageView" => {
                let path = item["path"].as_str().unwrap_or("");
                let mut bubble = tool(id,at,"view_image",path,"",state);
                bubble["tool"]["display"]["view"] = json!("image");
                bubble["tool"]["display"]["fullPath"] = json!(path);
                bubble["tool"]["display"]["path"] = json!(path);
                bubble
            },
            "Extension" => {
                let Some(kind) = item["kind"].as_str() else {
                    return;
                };
                if wait_tool(kind) {
                    return;
                }
                let arg = item["query"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| item.get("action").map(Value::to_string))
                    .unwrap_or_else(|| kind.to_owned());
                let output = item
                    .get("results")
                    .map(|results| {
                        results
                            .as_array()
                            .map(|rows| {
                                rows.iter()
                                    .map(|row| {
                                        ["title", "url", "snippet", "text"]
                                            .iter()
                                            .filter_map(|key| row[*key].as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n\n")
                            })
                            .unwrap_or_else(|| visible_text(results))
                    })
                    .unwrap_or_default();
                tool(id, at, kind, &arg, &output, state)
            }
            _ => return, // No Reasoning.raw_content, encrypted content or user prompts.
        };
        let mut bubble = bubble;
        resolve_image_path(&mut bubble, &self.cwd);
        let id = bubble["bubbleId"].as_str().unwrap().to_owned();
        // Completion timestamps must not move a running step behind later work.
        if let Some(previous) = self.bubbles.get(&id) {
            bubble["createdAt"] = previous["createdAt"].clone();
        }
        self.bubbles.insert(id, bubble);
    }

    fn refresh(&mut self) -> Result<bool, String> {
        let mut file = fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        if len < self.offset {
            self.offset = 0;
            self.cwd.clear();
            self.pending.clear();
            self.bubbles.clear();
            self.calls.clear();
        }
        if len == self.offset {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(self.offset))
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(READ_LIMIT)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        self.offset += bytes.len() as u64;
        self.pending.extend(bytes);
        if let Some(end) = self.pending.iter().rposition(|byte| *byte == b'\n') {
            let complete = self.pending.drain(..=end).collect::<Vec<_>>();
            for line in complete.split(|byte| *byte == b'\n') {
                if let Ok(record) = serde_json::from_slice::<Value>(line) {
                    self.record(&record);
                }
            }
        }
        // READ_LIMIT bounds one I/O tick, not history or a single JSON record.
        // Keep partial records across ticks, including records larger than a tick.
        if self.bubbles.len() > RETAIN {
            let mut order = self
                .bubbles
                .iter()
                .map(|(id, row)| {
                    (
                        row["createdAt"].as_str().unwrap_or("").to_owned(),
                        id.clone(),
                    )
                })
                .collect::<Vec<_>>();
            order.sort();
            for (_, id) in order.into_iter().take(self.bubbles.len() - RETAIN) {
                self.bubbles.remove(&id);
            }
            self.calls.retain(|_, id| self.bubbles.contains_key(id));
        }
        Ok(true)
    }
}

fn readers() -> &'static Mutex<HashMap<String, Reader>> {
    static READERS: OnceLock<Mutex<HashMap<String, Reader>>> = OnceLock::new();
    READERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn prepare(app: &tauri::AppHandle, runtime: &MirrorRuntime, session: &str) -> bool {
    let store = app.state::<Store>();
    if super::chatgpt_lifecycle::is_deleted(&store, session) || !crate::commands::session_is_chatgpt(&store, session) {
        return false;
    }
    super::chatgpt_desktop::resolve_thread_binding(&store, session);
    runtime.register_external_source(session);
    if !STARTED.swap(true, Ordering::SeqCst) {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("chatgpt-mirror".into())
            .spawn(move || loop {
                if let Some(runtime) = app.try_state::<Arc<MirrorRuntime>>() {
                    let subscribed = runtime.subscribed();
                    let keep = subscribed.iter().cloned().collect::<HashSet<_>>();
                    readers().lock().unwrap().retain(|id, _| keep.contains(id));
                    for id in subscribed {
                        if crate::commands::session_is_chatgpt(&app.state::<Store>(), &id) {
                            update(&app, &runtime, &id, false);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            });
        if spawned.is_err() {
            STARTED.store(false, Ordering::SeqCst);
        }
    }
    true
}

pub fn replay(app: &tauri::AppHandle, runtime: &MirrorRuntime, session: &str) {
    update(app, runtime, session, true);
}

fn update(app: &tauri::AppHandle, runtime: &MirrorRuntime, session: &str, force: bool) {
    let store=app.state::<Store>();
    let supplements=super::chatgpt_native::file_change_history(&store,session);
    let supplement_revision=supplements.iter().map(|r|format!("{}:{}",r["itemId"],r["revision"])).collect::<Vec<_>>().join(";");
    let mut readers = readers().lock().unwrap();
    if super::chatgpt_lifecycle::is_deleted(&store, session) {
        readers.remove(session);
        return;
    }
    if !readers.contains_key(session) {
        let path=super::chatgpt_workspaces::rollout_path(&store,session).unwrap_or_default();
        if path.as_os_str().is_empty() && supplements.is_empty(){return;}
        readers.insert(session.to_owned(), Reader::new(path));
    }
    let reader = readers.get_mut(session).unwrap();
    if reader.path.as_os_str().is_empty(){if let Some(path)=super::chatgpt_workspaces::rollout_path(&store,session){*reader=Reader::new(path);}}
    let refreshed=if reader.path.as_os_str().is_empty(){Ok(false)}else{reader.refresh()};
    match refreshed {
        Err(_) => {
            readers.remove(session);
            return;
        }
        Ok(false) if !force && reader.supplement_revision==supplement_revision => return,
        _ => {}
    }
    reader.supplement_revision=supplement_revision;
    let mut bubbles = reader.bubbles.values().cloned().collect::<Vec<_>>();
    for mut bubble in archive::file_supplement_bubbles(&supplements,&store.session_workspace(session).unwrap_or_default()){
        let key=&bubble["tool"]["display"];
        if let Some(index)=bubbles.iter().position(|existing|{
            let old=&existing["tool"]["display"];
            old["activity"]=="file" && old["sourceThreadId"]==key["sourceThreadId"] && old["sourceTurnId"]==key["sourceTurnId"] && old["sourceItemId"]==key["sourceItemId"]
        }){
            if bubbles[index]["tool"]["status"]=="loading" || bubble["tool"]["status"]!="loading"{
                bubble["bubbleId"]=bubbles[index]["bubbleId"].clone();bubbles[index]=bubble;
            }
        }else{bubbles.push(bubble);}
    }
    drop(readers);
    runtime.ingest_stream(
        &json!({"composerId":session,"ts":crate::store::now_ms(),"bubbles":bubbles,
            "authoritative":true}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mirror::store::UnavailableBubbles;

    fn item(value: Value) -> Value {
        json!({"timestamp":"2026-10-22T12:00:00.000Z","type":"event_msg","payload":{"type":"item_completed","item":value}})
    }

    #[test]
    fn chatgpt_mirror_plan_uses_public_markdown_text_and_settles_on_completion() {
        let mut reader = Reader::new(PathBuf::new());
        let text = "# 实施计划\n\n1. 检查输入🦅\n2. 验证结果\n";
        reader.record(&item(json!({"type":"Plan","id":"plan","text":text,
            "raw_content":"PRIVATE_MUST_NOT_EXPORT","encrypted_content":"PRIVATE_MUST_NOT_EXPORT"})));
        let step = crate::mirror::model::step_from_stream(&reader.bubbles["codex-item-plan"], "").unwrap();
        assert_eq!(reader.bubbles["codex-item-plan"]["text"], text);
        assert_eq!(step.detail, text.trim());
        assert!(!step.live);
        assert_eq!(step.facet.as_ref().unwrap()["activity"], "text");
        assert_eq!(step.facet.as_ref().unwrap()["phase"], "plan");
        assert_eq!(step.facet.as_ref().unwrap()["totalChars"], text.chars().count());
        reader.record(&item(json!({"type":"Plan","id":"empty","text":"",
            "raw_content":"PRIVATE_MUST_NOT_EXPORT"})));
        assert!(!reader.bubbles.contains_key("codex-item-empty"));
    }

    #[test]
    fn chatgpt_mirror_collab_calls_follow_the_call_status_not_the_child_status() {
        let mut reader = Reader::new(PathBuf::new());
        for (source, expected) in [("in_progress", "loading"), ("completed", "completed"),
            ("failed", "error"), ("cancelled", "cancelled")] {
            reader.record(&item(json!({"type":"CollabAgentToolCall","id":"collab",
                "tool":"wait","status":source,"receiver_thread_ids":["child"],
                "agents_states":{"child":{"status":"running"}}})));
            let step = crate::mirror::model::step_from_stream(&reader.bubbles["codex-item-collab"], "").unwrap();
            assert_eq!(step.status.as_deref(), Some(expected));
            assert_eq!(step.facet.as_ref().unwrap()["activity"], "subagent");
            assert_eq!(step.facet.as_ref().unwrap()["command"], "等待子代理 · child");
        }
        assert_eq!(reader.bubbles.len(), 1);
    }

    #[test]
    fn chatgpt_mirror_completed_paragraphs_are_not_streaming_typewriters() {
        let mut reader = Reader::new(PathBuf::new());
        for (id, text) in [("first", "先看 HelloMe 现有架构和可复用能力。"), ("second", "HelloMe 已有任务编排、人工确认、作品交付。合并后完整显示。") ] {
            reader.record(&item(json!({"type":"AgentMessage","id":id,
                "content":[{"type":"Text","text":text}]})));
            let step = crate::mirror::model::step_from_stream(&reader.bubbles[&format!("codex-item-{id}")], "").unwrap();
            assert!(!step.live);
            assert_eq!(step.detail, text);
        }
        reader.record(&json!({"type":"event_msg","payload":{"type":"item_started",
            "item":{"type":"AgentMessage","id":"growing","content":[{"type":"Text","text":"刚收到的进度"}]}}}));
        assert_eq!(reader.bubbles["codex-item-growing"]["live"], true);
        let runtime = MirrorRuntime::new(Arc::new(UnavailableBubbles));
        runtime.register_external_source("chatgpt-progress");
        runtime.subscribe("chatgpt-progress", "proof");
        let ingest = |reader: &Reader| runtime.ingest_stream(&json!({"composerId":"chatgpt-progress",
            "authoritative":true,"bubbles":[reader.bubbles["codex-item-growing"]]}));
        ingest(&reader);
        reader.record(&item(json!({"type":"AgentMessage","id":"growing",
            "content":[{"type":"Text","text":"刚收到的进度"}]})));
        ingest(&reader);
        assert_eq!(runtime.snapshot("chatgpt-progress")["steps"][0]["live"], false,
            "An unchanged paragraph still settles when its completed event arrives");
    }

    #[test]
    fn chatgpt_mirror_preserves_presentation_and_original_tool_bodies() {
        let mut reader = Reader::new(PathBuf::new());
        let script = "text(await tools.exec_command({cmd:'Get-Content skills_src/packages/agent/manifest.json -Raw'}));";
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"wrapper","name":"exec","input":script}}));
        reader.record(&item(json!({"type":"CommandExecution","id":"native",
            "command":["pwsh.exe","-Command","Get-Content skills_src/packages/agent/manifest.json -Raw"],
            "aggregated_output":"native output", "exit_code":0})));
        let step = crate::mirror::model::step_from_stream(&reader.bubbles["codex-item-native"], "").unwrap();
        assert_eq!(step.facet.as_ref().unwrap()["activity"], "command");
        assert_eq!(step.facet.as_ref().unwrap()["shell"], "pwsh.exe");
        assert_eq!(step.facet.as_ref().unwrap()["command"], "Get-Content skills_src/packages/agent/manifest.json -Raw");
        assert_eq!(step.preview.as_ref().unwrap()["command"], "pwsh.exe -Command Get-Content skills_src/packages/agent/manifest.json -Raw");
        let wrapper = crate::mirror::model::step_from_stream(&reader.bubbles["codex-call-wrapper"], "").unwrap();
        assert_eq!(wrapper.facet.as_ref().unwrap()["activity"], "bridge");
        assert_eq!(wrapper.facet.as_ref().unwrap()["command"], script);
        assert_eq!(step.preview.as_ref().unwrap()["output"], "native output");
    }

    #[test]
    fn chatgpt_mirror_command_scripts_follow_the_actual_shell() {
        for (launcher, flag) in [("C:\\Windows\\System32\\cmd.exe", "/C"),
            ("/bin/bash", "-lc"), ("/bin/zsh", "-c"), ("pwsh.exe", "-COMMAND")] {
            let script = "echo 🦅\n\necho end";
            let command = json!({"command":[launcher,flag,script]});
            assert_eq!(command_script(&command), Some((script,launcher.chars().count()+flag.chars().count()+2)));
            assert_eq!(command_shell(&command), Some(launcher));
        }
        assert_eq!(command_script(&json!({"command":["python","-c","print('x')"]})), None);
        assert_eq!(command_script(&json!({"command":["bash","-c"]})), None);
    }

    #[test]
    fn chatgpt_mirror_keeps_aliased_destructured_and_computed_tool_batches() {
        let mut reader = Reader::new(PathBuf::new());
        for (i, work) in [
            "const run = tools.exec_command; text(await run({cmd:'cargo test'}));",
            "const {exec_command: run} = tools; text(await run({cmd:'cargo test'}));",
            "const run = tools['exec_command']; text(await run({cmd:'cargo test'}));",
            "const run = tools . exec_command; text(await run({cmd:'cargo test'}));",
        ]
        .iter()
        .enumerate()
        {
            let script = format!(
                "{work} text(await tools.mcp__linger__wait_for_user_input({{message:'ready'}}));"
            );
            assert!(!wait_only_script(&script));
            reader.record(&json!({"type":"response_item","payload":{
                "type":"custom_tool_call","call_id":format!("mixed-{i}"),"name":"exec","input":script}}));
        }
        assert_eq!(reader.bubbles.len(), 4);
        assert!(wait_only_script(
            "text(await tools.mcp__linger__wait_for_user_input({message:'ready'}));"
        ));
        assert!(!wait_only_script("await tools . wait({cell_id:'1'});"));
    }

    #[test]
    fn chatgpt_mirror_reports_output_truncation_at_unicode_and_block_boundaries() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&json!({"type":"response_item","payload":{
            "type":"function_call","call_id":"long","name":"query","arguments":"{}"}}));
        for (output, expected) in [
            (json!("字".repeat(32_000)), false),
            (json!("字".repeat(32_001)), true),
            (
                json!({"content":[{"type":"Text","text":"字".repeat(31_999)}, {"type":"text","text":""}]}),
                false,
            ),
            (
                json!({"content":[{"type":"Text","text":"字".repeat(32_000)}, {"type":"text","text":""}]}),
                true,
            ),
            (json!("short replacement"), false),
        ] {
            reader.record(&json!({"type":"response_item","payload":{
                "type":"function_call_output","call_id":"long","output":output}}));
            let preview = &reader.bubbles["codex-call-long"]["tool"]["preview"];
            assert_eq!(preview["truncated"], expected);
            assert_eq!(preview["outputTruncated"], expected);
            assert!(preview["output"].as_str().unwrap().chars().count() <= 32_000);
        }
        reader.record(&item(
            json!({"type":"McpToolCall","id":"native-long","server":"example",
            "tool":"query","result":{"content":[{"type":"text","text":"字".repeat(32_001)}]}}),
        ));
        assert_eq!(
            reader.bubbles["codex-item-native-long"]["tool"]["preview"]["truncated"],
            true
        );

        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"long-command","name":"exec","input":"x".repeat(16_001)}}));
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"long-command","output":"ok"}}));
        let preview = &reader.bubbles["codex-call-long-command"]["tool"]["preview"];
        assert_eq!(preview["commandTruncated"], true);
        assert_eq!(preview["outputTruncated"], false);
        assert_eq!(preview["truncated"], true);
        assert_eq!(preview["command"].as_str().unwrap().len(), 16_000);
    }

    #[test]
    fn chatgpt_mirror_preserves_raw_commands_and_all_parsed_fallbacks() {
        let mut reader = Reader::new(PathBuf::new());
        let parsed = json!([{"cmd":"pwd"},{"cmd":"rg Text src"}]);
        for (id, command, expected) in [
            ("string", json!("pwd; rg Text src"), "pwd; rg Text src"),
            (
                "array",
                json!(["sh", "-lc", "pwd; rg Text src"]),
                "sh -lc pwd; rg Text src",
            ),
            ("missing", Value::Null, "pwd\nrg Text src"),
            ("empty", json!([]), "pwd\nrg Text src"),
        ] {
            reader.record(&item(
                json!({"type":"CommandExecution","id":id,"status":"completed",
                "command":command,"parsed_cmd":parsed}),
            ));
            assert_eq!(
                reader.bubbles[&format!("codex-item-{id}")]["tool"]["preview"]["command"],
                expected
            );
        }
    }

    #[test]
    fn chatgpt_mirror_keeps_exec_batches_that_mention_wait_tools() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"batch","name":"exec",
            "input":"text(await tools.exec_command({cmd: 'rg mcp__linger__wait_for_user_input'}))"}}));
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"batch",
            "output":{"content":[{"type":"text","text":"matched source"}],"isError":true}}}));
        assert_eq!(reader.bubbles.len(), 1);
        assert_eq!(
            reader.bubbles["codex-call-batch"]["toolResult"],
            "matched source"
        );
        assert_eq!(
            reader.bubbles["codex-call-batch"]["tool"]["status"],
            "error"
        );
        for name in [
            "clock.sleep",
            "mcp__linger__wait_for_user_input",
            "linger.wait_for_user_input",
        ] {
            reader.record(&json!({"type":"response_item","payload":{
                "type":"function_call","call_id":name,"name":name,"arguments":"{}"}}));
        }
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"wait-wrapper","name":"exec",
            "input":"text(await tools.mcp__linger__wait_for_user_input({message: 'ready'}))"}}));
        assert_eq!(reader.bubbles.len(), 1);
        reader.record(&json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"mixed","name":"exec",
            "input":"text(await tools.exec_command({cmd:'cargo test'})); text(await tools.mcp__linger__wait_for_user_input({message:'ready'}))"}}));
        assert_eq!(reader.bubbles.len(), 2);
    }

    #[test]
    fn chatgpt_mirror_preserves_execution_waits_and_their_final_results() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(
            &json!({"type":"response_item","payload":{"type":"function_call",
            "call_id":"execution-wait","name":"wait","arguments":"{\"cell_id\":\"42\"}"}}),
        );
        reader.record(
            &json!({"type":"response_item","payload":{"type":"function_call_output",
            "call_id":"execution-wait","output":[{"type":"input_text","text":"WAIT_RESULT_END"}]}}),
        );
        assert_eq!(
            reader.bubbles["codex-call-execution-wait"]["toolResult"],
            "WAIT_RESULT_END"
        );
        assert_eq!(
            reader.bubbles["codex-call-execution-wait"]["tool"]["status"],
            "completed"
        );
    }

    #[test]
    fn chatgpt_mirror_includes_search_images_and_final_messages() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&item(json!({"type":"Extension","id":"web","kind":"web.search",
            "query":"rust docs","results":[{"title":"Docs","url":"https://example.com","snippet":"Found"}]})));
        reader.record(&item(
            json!({"type":"ImageView","id":"image","path":"C:/preview.png"}),
        ));
        reader.record(&item(
            json!({"type":"AgentMessage","id":"final","phase":"final_answer",
            "content":[{"type":"Text","text":"Done"}]}),
        ));
        reader.record(&item(
            json!({"type":"Extension","id":"sleep","kind":"clock.sleep"}),
        ));
        assert_eq!(reader.bubbles.len(), 3);
        assert_eq!(reader.bubbles["codex-item-web"]["tool"]["arg"], "rust docs");
        assert!(reader.bubbles["codex-item-web"]["toolResult"]
            .as_str()
            .unwrap()
            .contains("Found"));
        assert_eq!(
            reader.bubbles["codex-item-image"]["tool"]["arg"],
            "C:/preview.png"
        );
        assert_eq!(reader.bubbles["codex-item-final"]["text"], "Done");
    }

    #[test]
    fn chatgpt_mirror_started_items_wait_for_output_and_keep_their_order() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&json!({"type":"event_msg","timestamp":"2026-10-23T01:00:00Z",
            "payload":{"type":"item_started","item":{"id":"cmd","type":"CommandExecution","command":"cargo test"}}}));
        assert_eq!(
            reader.bubbles["codex-item-cmd"]["tool"]["status"],
            "loading"
        );
        let runtime = MirrorRuntime::new(Arc::new(UnavailableBubbles));
        runtime.register_external_source("mcp-test");
        runtime.subscribe("mcp-test", "phone");
        let ingest = |reader: &Reader| {
            runtime.ingest_stream(&json!({"composerId":"mcp-test",
            "authoritative":true,"bubbles":reader.bubbles.values().collect::<Vec<_>>()}))
        };
        ingest(&reader);
        reader.record(&item(
            json!({"id":"cmd","type":"CommandExecution","command":"cargo test",
            "exit_code":0,"aggregated_output":"first output"}),
        ));
        ingest(&reader);
        // A corrected final record must reach the phone even after completion.
        reader.record(&item(
            json!({"id":"cmd","type":"CommandExecution","command":"cargo test",
            "exit_code":101,"aggregated_output":"late failure"}),
        ));
        ingest(&reader);
        let snapshot = runtime.snapshot("mcp-test");
        assert_eq!(snapshot["steps"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["steps"][0]["status"], "error");
        assert_eq!(snapshot["steps"][0]["createdAt"], "2026-10-23T01:00:00Z");
        let body = runtime.step_body("mcp-test", "codex-item-cmd");
        assert_eq!(body["command"], "cargo test");
        assert_eq!(body["output"], "late failure");
        assert_eq!(body["exitCode"], 101);
    }

    #[test]
    fn chatgpt_mirror_command_outcomes_keep_raw_status_and_metadata() {
        for (id, code, output, empty) in [
            ("no-match", 1, json!(""), true),
            ("io-error", 2, json!("rg: missing file"), false),
            ("unknown-output", 1, Value::Null, false),
        ] {
            let mut reader = Reader::new(PathBuf::new());
            reader.record(&item(json!({"id":id,"type":"CommandExecution",
                "command":["pwsh.exe","-Command","rg missing ."],"status":"failed",
                "exit_code":code,"aggregated_output":output})));
            let bubble = &reader.bubbles[&format!("codex-item-{id}")];
            let step = crate::mirror::model::step_from_stream(bubble, "").unwrap().to_json();
            assert_eq!(step["status"], "error", "source failure must stay available");
            assert_eq!(step["facet"]["exitCode"], code);
            assert_eq!(step["facet"]["outputEmpty"], empty);
            assert_eq!(step["facet"]["command"], "rg missing .");
        }
    }

    #[test]
    fn chatgpt_mirror_reads_history_and_records_larger_than_one_io_tick() {
        let path = std::env::temp_dir().join(format!(
            "linger-mirror-large-{}-{}.jsonl",
            std::process::id(),
            crate::store::now_ms()
        ));
        let first = item(json!({"type":"ImageView","id":"first","path":"first.png"}));
        let large = json!({"type":"response_item","payload":{"type":"custom_tool_call_output",
            "call_id":"large","output":"x".repeat(READ_LIMIT as usize + 512)}});
        let call = json!({"type":"response_item","payload":{"type":"custom_tool_call",
            "call_id":"large","name":"exec","input":"large output"}});
        let last = item(json!({"type":"ImageView","id":"last","path":"last.png"}));
        fs::write(&path, format!("{first}\n{call}\n{large}\n{last}\n")).unwrap();
        let mut reader = Reader::new(path.clone());
        while reader.refresh().unwrap() {}
        assert_eq!(reader.bubbles.len(), 3);
        assert!(reader.bubbles.contains_key("codex-item-first"));
        assert!(reader.bubbles.contains_key("codex-item-last"));
        assert_eq!(
            reader.bubbles["codex-call-large"]["toolResult"]
                .as_str()
                .unwrap()
                .len(),
            32_000
        );
        assert!(reader.pending.is_empty());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn chatgpt_mirror_reads_visible_commands_diffs_and_progress_without_reasoning_or_wait_noise() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&item(json!({"type":"Reasoning","id":"hidden","raw_content":["hidden reasoning"],"summary_text":["hidden"]})));
        reader.record(&item(json!({"type":"McpToolCall","id":"wait","server":"linger","tool":"wait_for_user_input"})));
        assert!(reader.bubbles.is_empty());
        reader.record(&item(json!({"type":"AgentMessage","id":"note","phase":"commentary","content":[{"type":"Text","text":"检查文件"}]})));
        reader.record(&item(json!({"type":"CommandExecution","id":"cmd","status":"completed","parsed_cmd":[{"cmd":"cargo test"}],"aggregated_output":"ok\nsecond line","exit_code":0})));
        reader.record(&item(json!({"type":"FileChange","id":"edit","status":"completed","changes":{"src/a.rs":{"unified_diff":"@@ -1 +1 @@\n-old\n+new"}}})));
        let runtime = MirrorRuntime::new(Arc::new(UnavailableBubbles));
        runtime.register_external_source("mcp-123-1");
        runtime.subscribe("mcp-123-1", "phone");
        runtime.ingest_stream(&json!({"composerId":"mcp-123-1","bubbles":reader.bubbles.values().collect::<Vec<_>>()}));
        let snapshot = runtime.snapshot("mcp-123-1");
        assert!(snapshot["error"].is_null());
        assert_eq!(snapshot["steps"].as_array().unwrap().len(), 3);
        assert_eq!(
            runtime.step_body("mcp-123-1", "codex-item-cmd")["output"],
            "ok\nsecond line"
        );
        assert_eq!(
            runtime.step_body("mcp-123-1", "codex-item-edit")["kind"],
            "diff"
        );
        assert!(runtime.snapshot("mcp-other")["steps"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn desktop_turn_aborted_cancels_unfinished_mirror_tools() {
        let mut reader = Reader::new(PathBuf::new());
        reader.record(&json!({"type":"response_item","payload":{
            "type":"function_call","call_id":"pending","name":"search","arguments":"query"}}));
        assert_eq!(reader.bubbles["codex-call-pending"]["tool"]["status"], "loading");
        reader.record(&json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t"}}));
        assert_eq!(reader.bubbles["codex-call-pending"]["tool"]["status"], "cancelled");
    }

    #[test]
    fn chatgpt_mirror_tails_partial_records_and_settles_tool_calls_without_duplicates() {
        let path = std::env::temp_dir().join(format!(
            "linger-chatgpt-mirror-{}-{}.jsonl",
            std::process::id(),
            crate::store::now_ms()
        ));
        let start = json!({"timestamp":"2026-10-22T12:00:00.000Z","type":"response_item","payload":{"type":"function_call","call_id":"call-1","name":"search","arguments":"query"}});
        let end = json!({"timestamp":"2026-10-22T12:00:01.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call-1","output":"found"}}).to_string();
        fs::write(&path, format!("{start}\n{}", &end[..end.len() / 2])).unwrap();
        let mut reader = Reader::new(path.clone());
        assert!(reader.refresh().unwrap());
        assert_eq!(reader.bubbles.len(), 1);
        assert_eq!(
            reader.bubbles.values().next().unwrap()["tool"]["status"],
            "loading"
        );
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", &end[end.len() / 2..]).unwrap();
        assert!(reader.refresh().unwrap());
        assert_eq!(reader.bubbles.len(), 1);
        assert_eq!(
            reader.bubbles.values().next().unwrap()["tool"]["status"],
            "completed"
        );
        assert!(!reader.refresh().unwrap());
        drop(file);
        let _ = fs::remove_file(path);
    }
}
