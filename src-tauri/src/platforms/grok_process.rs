//! 把 Grok ACP 的 Thought / Tool 收成过程镜像能 ingest 的气泡。
//!
//! 不写 Cursor 库、不进 `composerLive`。气泡 id 是 `gthink-*` / `gtool-*`，
//! 同一段思考共用一只 id，好让前端打字机接着吐而不是每字一行。

use std::collections::HashMap;

use serde_json::{json, Value};

use super::grok_map::{Mapped, ToolFile};
use crate::mirror::model::{diff_preview, ms_to_iso_utc};

/// 同一轮连接重试共用这一行，后一次重试盖掉前一次的文案。
const NETWORK_RETRY_ID: &str = "grok-network-retry";

#[derive(Debug, Default)]
pub struct SessionProcess {
    bubbles: Vec<Value>,
    index: HashMap<String, usize>,
    think_id: Option<String>,
    think_started_ms: Option<i64>,
    next_seq: u64,
    /// 每产出一帧气泡就加一。镜像 ingest 用它丢掉过期的回放。
    frame_seq: u64,
    tools: HashMap<String, String>,
}

impl SessionProcess {
    pub fn bubbles(&self) -> &[Value] {
        &self.bubbles
    }

    pub fn seq(&self) -> u64 {
        self.frame_seq
    }

    /// Keep typed output attachments visible beside their tool, using the same
    /// text/Markdown surface and output viewer for every ACP engine.
    pub fn apply_with_output(&mut self, mapped: &Mapped, output: &str, now_ms: i64) -> Vec<Value> {
        let mut out = self.apply(mapped, now_ms);
        if let Mapped::Tool { id, .. } = mapped {
            if !output.is_empty() {
                let bubble_id = format!("goutput-{id}");
                let mut text = self.bubble(&bubble_id).and_then(|b| b["text"].as_str()).unwrap_or("").to_owned();
                crate::artifacts::append_unique_links(&mut text, output);
                let bubble = json!({"bubbleId":bubble_id,"type":2,"text":text,
                    "createdAt":self.created_at_of(&bubble_id,now_ms),"live":false});
                self.upsert(bubble.clone()); self.bump(); out.push(bubble);
            }
        }
        out
    }

    fn bump(&mut self) -> u64 {
        self.frame_seq += 1;
        self.frame_seq
    }

    /// 这一拍改过的气泡（含刚落定的思考），按时间顺序。
    pub fn apply(&mut self, mapped: &Mapped, now_ms: i64) -> Vec<Value> {
        let out = match mapped {
            Mapped::Ignore => Vec::new(),
            Mapped::Text(_) => {
                let mut out = Vec::new();
                if let Some(retry) = self.finish_retry(now_ms) {
                    out.push(retry);
                }
                out.extend(self.settle_think(now_ms));
                out
            }
            // 回合结束只补思考时长。这一拍常常就是还开着的 wait_for_user_input，
            // 不能把它改成 cancelled。连接重试这一行改成完成，不再转圈。
            Mapped::TurnEnd => {
                let mut out = Vec::new();
                if let Some(retry) = self.finish_retry(now_ms) {
                    out.push(retry);
                }
                out.extend(self.settle_think(now_ms));
                out
            }
            Mapped::Thought(text) => {
                if text.trim().is_empty() {
                    Vec::new()
                } else {
                    let mut out = Vec::new();
                    if let Some(retry) = self.finish_retry(now_ms) {
                        out.push(retry);
                    }
                    out.push(self.append_thought(text, now_ms));
                    out
                }
            }
            Mapped::Retry {
                attempt,
                max,
                reason,
            } => {
                let mut out = Vec::new();
                if let Some(think) = self.settle_think(now_ms) {
                    out.push(think);
                }
                let title = super::grok_map::retry_label(*attempt, *max, reason);
                out.push(self.upsert_tool(
                    NETWORK_RETRY_ID,
                    Some(title.as_str()),
                    Some("loading"),
                    None,
                    now_ms,
                ));
                out
            }
            Mapped::Tool {
                id,
                title,
                status,
                file,
            } => {
                let mut out = Vec::new();
                if let Some(retry) = self.finish_retry(now_ms) {
                    out.push(retry);
                }
                if let Some(think) = self.settle_think(now_ms) {
                    out.push(think);
                }
                out.push(self.upsert_tool(
                    id,
                    title.as_deref(),
                    status.as_deref(),
                    file.as_ref(),
                    now_ms,
                ));
                out
            }
        };
        if !out.is_empty() {
            self.bump();
        }
        out
    }

    /// 回合结束 / 取消：思考补时长，还在转的工具改成 cancelled。
    pub fn settle_open(&mut self, now_ms: i64) -> Vec<Value> {
        let mut out = Vec::new();
        if let Some(think) = self.settle_think(now_ms) {
            out.push(think);
        }
        out.extend(self.cancel_open_tools(now_ms));
        if !out.is_empty() {
            self.bump();
        }
        out
    }

    /// 工具前面的正文是进度。接进当前思考，过程里能展开看到，不另起聊天框。
    pub fn note_progress(&mut self, text: &str, now_ms: i64) -> Option<Value> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let current = self
            .think_id
            .clone()
            .map(|id| self.thinking_of(&id))
            .unwrap_or_default();
        let glued = if current.trim().is_empty() {
            text.to_string()
        } else {
            format!("\n\n{text}")
        };
        Some(self.append_thought(&glued, now_ms))
    }

    pub fn settle_think(&mut self, now_ms: i64) -> Option<Value> {
        let id = self.think_id.take()?;
        let started = self.think_started_ms.take().unwrap_or(now_ms);
        let thinking = self.thinking_of(&id);
        if thinking.trim().is_empty() {
            return None;
        }
        let created = self.created_at_of(&id, now_ms);
        // 前端用 `!durationMs` 判还在想：0 在 JS 里是 falsy，会一直转。
        let duration = (now_ms - started).max(1);
        let bubble = think_bubble(&id, &thinking, &created, Some(duration));
        self.upsert(bubble.clone());
        Some(bubble)
    }

    fn append_thought(&mut self, text: &str, now_ms: i64) -> Value {
        let id = match &self.think_id {
            Some(id) => id.clone(),
            None => {
                self.next_seq += 1;
                let id = format!("gthink-{}", self.next_seq);
                self.think_id = Some(id.clone());
                self.think_started_ms = Some(now_ms);
                id
            }
        };
        let thinking = format!("{}{text}", self.thinking_of(&id));
        let created = self.created_at_of(&id, now_ms);
        let bubble = think_bubble(&id, &thinking, &created, None);
        self.upsert(bubble.clone());
        bubble
    }

    /// 重试已经过去（模型继续干活，或这一轮结束）。还在转就收成完成。
    fn finish_retry(&mut self, now_ms: i64) -> Option<Value> {
        let bubble_id = self.tools.get(NETWORK_RETRY_ID)?.clone();
        let prev = self.bubble(&bubble_id)?;
        let status = prev
            .get("tool")
            .and_then(|tool| tool.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if matches!(status, "completed" | "error" | "cancelled") {
            return None;
        }
        let name = prev
            .get("tool")
            .and_then(|tool| tool.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("正在重试")
            .to_string();
        Some(self.upsert_tool(
            NETWORK_RETRY_ID,
            Some(name.as_str()),
            Some("completed"),
            None,
            now_ms,
        ))
    }

    fn upsert_tool(
        &mut self,
        acp_id: &str,
        title: Option<&str>,
        status: Option<&str>,
        file: Option<&ToolFile>,
        now_ms: i64,
    ) -> Value {
        let key = if acp_id.trim().is_empty() {
            title.unwrap_or("tool").to_string()
        } else {
            acp_id.to_string()
        };
        let bubble_id = self
            .tools
            .entry(key)
            .or_insert_with(|| {
                self.next_seq += 1;
                format!("gtool-{}", self.next_seq)
            })
            .clone();
        let created = self.created_at_of(&bubble_id, now_ms);
        let prev = self.bubble(&bubble_id);
        let raw_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                prev.and_then(|b| {
                    b.get("tool")
                        .and_then(|t| t.get("name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                })
            })
            .unwrap_or_else(|| "tool".into());
        // [linger-mirror-ui-20260930] parse Grok tool titles into name+arg
        let (mut name, mut arg) = split_tool_title(&raw_title).unwrap_or_else(|| {
            let prev_arg = prev
                .and_then(|b| b.get("tool"))
                .and_then(|t| t.get("arg"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (raw_title, prev_arg)
        });
        if arg.is_empty() {
            arg = prev
                .and_then(|b| b.get("tool"))
                .and_then(|t| t.get("arg"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        arg = clean_tool_path(&arg);
        let mut old_text = String::new();
        let mut new_text = String::new();
        if let Some(file) = file {
            if arg.is_empty() && !file.path.is_empty() {
                arg = clean_tool_path(&file.path);
            }
            old_text = file.old_text.clone();
            new_text = file.new_text.clone();
        }
        let preview = if !old_text.is_empty() || !new_text.is_empty() {
            diff_preview(&old_text, &new_text)
        } else {
            prev.and_then(|b| b.get("tool"))
                .and_then(|t| t.get("preview"))
                .cloned()
                .unwrap_or(Value::Null)
        };
        if !preview.is_null() && !arg.is_empty() {
            name = file_edit_name(&name, &old_text, &new_text);
        }
        let status = status
            .map(stream_status)
            .or_else(|| {
                prev.and_then(|b| {
                    b.get("tool")
                        .and_then(|t| t.get("status"))
                        .and_then(Value::as_str)
                        .map(stream_status)
                })
            })
            .unwrap_or("loading");
        let bubble = json!({
            "bubbleId": bubble_id,
            "type": 2,
            "text": "",
            "thinking": "",
            "createdAt": created,
            "tool": {
                "name": name,
                "status": status,
                "arg": arg,
                "preview": preview,
            },
        });
        self.upsert(bubble.clone());
        bubble
    }

    fn cancel_open_tools(&mut self, now_ms: i64) -> Vec<Value> {
        let mut todo: Vec<(String, String, String, String, Value)> = Vec::new();
        for bubble in &self.bubbles {
            let Some(tool) = bubble.get("tool") else {
                continue;
            };
            let status = tool.get("status").and_then(Value::as_str).unwrap_or("");
            if matches!(status, "completed" | "error" | "cancelled") {
                continue;
            }
            let Some(id) = bubble.get("bubbleId").and_then(Value::as_str) else {
                continue;
            };
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool");
            let arg = tool.get("arg").and_then(Value::as_str).unwrap_or("");
            let preview = tool.get("preview").cloned().unwrap_or(Value::Null);
            todo.push((
                id.to_string(),
                name.to_string(),
                self.created_at_of(id, now_ms),
                arg.to_string(),
                preview,
            ));
        }
        let mut out = Vec::new();
        for (id, name, created, arg, preview) in todo {
            let bubble = json!({
                "bubbleId": id,
                "type": 2,
                "text": "",
                "thinking": "",
                "createdAt": created,
                "tool": { "name": name, "status": "cancelled", "arg": arg, "preview": preview },
            });
            self.upsert(bubble.clone());
            out.push(bubble);
        }
        out
    }

    fn thinking_of(&self, id: &str) -> String {
        self.bubble(id)
            .and_then(|b| b.get("thinking"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn created_at_of(&self, id: &str, now_ms: i64) -> String {
        self.bubble(id)
            .and_then(|b| b.get("createdAt"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| ms_to_iso_utc(now_ms))
    }

    fn bubble(&self, id: &str) -> Option<&Value> {
        self.index.get(id).and_then(|&i| self.bubbles.get(i))
    }

    fn upsert(&mut self, bubble: Value) {
        let Some(id) = bubble.get("bubbleId").and_then(Value::as_str) else {
            return;
        };
        if id.is_empty() {
            return;
        }
        if let Some(&i) = self.index.get(id) {
            self.bubbles[i] = bubble;
        } else {
            self.index.insert(id.to_string(), self.bubbles.len());
            self.bubbles.push(bubble);
        }
    }
}

fn think_bubble(id: &str, thinking: &str, created: &str, duration_ms: Option<i64>) -> Value {
    let mut bubble = json!({
        "bubbleId": id,
        "type": 2,
        "text": "",
        "thinking": thinking,
        "createdAt": created,
    });
    if let Some(ms) = duration_ms {
        bubble["thinkingDurationMs"] = json!(ms);
    }
    bubble
}

// [linger-mirror-ui-20260930] parse Grok tool titles into name+arg
fn clean_tool_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('`')
        .trim()
        .trim_matches('"')
        .trim()
        .to_string()
}

/// `search_replace` 不是前端认识的文件动词。有差异时改成 edit/write，卡片才能预览和对比。
fn file_edit_name(name: &str, old_text: &str, new_text: &str) -> String {
    let key = name.to_ascii_lowercase();
    if !matches!(
        key.as_str(),
        "search_replace" | "strreplace" | "str_replace" | "apply_patch"
    ) {
        return name.to_string();
    }
    if old_text.is_empty() && !new_text.is_empty() {
        "write_file".to_string()
    } else {
        "edit_file".to_string()
    }
}

fn split_tool_title(title: &str) -> Option<(String, String)> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    const VERBS: &[&str] = &[
        "read_file_v2",
        "edit_file_v2",
        "delete_file",
        "run_terminal_command_v2",
        "ripgrep_raw_search",
        "glob_file_search",
        "read_lints",
        "read_file",
        "write_file",
        "edit_file",
        "Execute",
        "Shell",
        "Bash",
        "Read",
        "Write",
        "Edit",
        "Delete",
        "Search",
        "Grep",
        "Glob",
        "execute",
        "shell",
        "bash",
        "read",
        "write",
        "edit",
        "delete",
        "search",
        "grep",
        "glob",
    ];
    for verb in VERBS {
        if title.eq_ignore_ascii_case(verb) {
            return Some(((*verb).to_string(), String::new()));
        }
        let prefix = format!("{verb} ");
        // 按字节切会落在汉字中间，整次文件镜像的锁就毒掉了，后面的回复也不再落盘。
        if let Some(head) = title.get(..prefix.len()) {
            if head.eq_ignore_ascii_case(&prefix) {
                let rest = title[prefix.len()..].trim().to_string();
                return Some(((*verb).to_string(), rest));
            }
        }
    }
    None
}

fn stream_status(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "success" => "completed",
        "failed" | "error" => "error",
        "cancelled" | "canceled" => "cancelled",
        _ => "loading",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn thought_chunks_share_one_bubble_until_a_tool_settles_them() {
        let mut proc = SessionProcess::default();
        let first = proc.apply(&Mapped::Thought("先".into()), 1_000);
        let second = proc.apply(&Mapped::Thought("看看".into()), 1_100);
        assert_eq!(first[0]["bubbleId"], second[0]["bubbleId"]);
        assert_eq!(second[0]["thinking"], json!("先看看"));
        assert!(second[0].get("thinkingDurationMs").is_none());

        let after_tool = proc.apply(
            &Mapped::Tool {
                id: "t1".into(),
                title: Some("read_file README.md".into()),
                status: Some("pending".into()),
                file: None,
            },
            1_500,
        );
        assert_eq!(after_tool.len(), 2);
        assert_eq!(after_tool[0]["thinkingDurationMs"], json!(500));
        assert_eq!(after_tool[1]["tool"]["name"], json!("read_file"));
        assert_eq!(after_tool[1]["tool"]["arg"], json!("README.md"));
        assert_eq!(after_tool[1]["tool"]["status"], json!("loading"));
        assert_eq!(proc.bubbles().len(), 2);
    }

    #[test]
    fn a_later_thought_opens_a_new_bubble() {
        let mut proc = SessionProcess::default();
        proc.apply(&Mapped::Thought("一".into()), 1_000);
        proc.apply(
            &Mapped::Tool {
                id: "t1".into(),
                title: Some("read".into()),
                status: Some("completed".into()),
                file: None,
            },
            1_200,
        );
        let again = proc.apply(&Mapped::Thought("二".into()), 1_300);
        assert_eq!(again[0]["thinking"], json!("二"));
        assert_ne!(again[0]["bubbleId"], proc.bubbles()[0]["bubbleId"]);
        assert_eq!(proc.bubbles().len(), 3);
    }

    #[test]
    fn tool_updates_reuse_the_same_row() {
        let mut proc = SessionProcess::default();
        let start = proc.apply(
            &Mapped::Tool {
                id: "call-1".into(),
                title: Some("read_file".into()),
                status: Some("in_progress".into()),
                file: None,
            },
            10,
        );
        let done = proc.apply(
            &Mapped::Tool {
                id: "call-1".into(),
                title: Some("read_file".into()),
                status: Some("completed".into()),
                file: None,
            },
            20,
        );
        assert_eq!(start[0]["bubbleId"], done[0]["bubbleId"]);
        assert_eq!(done[0]["tool"]["status"], json!("completed"));
        assert_eq!(proc.bubbles().len(), 1);
    }

    #[test]
    fn a_status_only_update_keeps_the_title() {
        let mut proc = SessionProcess::default();
        proc.apply(
            &Mapped::Tool {
                id: "c1".into(),
                title: Some("read_file README.md".into()),
                status: Some("pending".into()),
                file: None,
            },
            10,
        );
        let done = proc.apply(
            &Mapped::Tool {
                id: "c1".into(),
                title: None,
                status: Some("completed".into()),
                file: None,
            },
            20,
        );
        assert_eq!(done[0]["tool"]["name"], json!("read_file"));
        assert_eq!(done[0]["tool"]["arg"], json!("README.md"));
        assert_eq!(done[0]["tool"]["status"], json!("completed"));
        assert_eq!(proc.bubbles().len(), 1);
    }

    #[test]
    fn a_file_diff_stays_on_the_tool_after_a_status_update() {
        let mut proc = SessionProcess::default();
        proc.apply(
            &Mapped::Tool {
                id: "c-edit".into(),
                title: Some("search_replace".into()),
                status: Some("pending".into()),
                file: Some(ToolFile {
                    path: "src/a.rs".into(),
                    old_text: "let a = 1;".into(),
                    new_text: "let a = 2;".into(),
                }),
            },
            10,
        );
        let done = proc.apply(
            &Mapped::Tool {
                id: "c-edit".into(),
                title: None,
                status: Some("completed".into()),
                file: None,
            },
            20,
        );
        assert_eq!(done[0]["tool"]["name"], json!("edit_file"));
        assert_eq!(done[0]["tool"]["arg"], json!("src/a.rs"));
        assert_eq!(done[0]["tool"]["status"], json!("completed"));
        assert_eq!(done[0]["tool"]["preview"]["kind"], json!("diff"));
        let lines = done[0]["tool"]["preview"]["lines"]
            .as_array()
            .expect("lines");
        assert!(lines
            .iter()
            .any(|line| line["t"] == json!("-") && line["s"] == json!("let a = 1;")));
        assert!(lines
            .iter()
            .any(|line| line["t"] == json!("+") && line["s"] == json!("let a = 2;")));
    }

    #[test]
    fn settle_open_cancels_in_flight_tools() {
        let mut proc = SessionProcess::default();
        proc.apply(&Mapped::Thought("想".into()), 10);
        proc.apply(
            &Mapped::Tool {
                id: "c1".into(),
                title: Some("read_file".into()),
                status: Some("pending".into()),
                file: None,
            },
            20,
        );
        let out = proc.settle_open(30);
        assert_eq!(out.len(), 1, "思考已随工具落定，只剩工具取消");
        assert_eq!(out[0]["tool"]["status"], json!("cancelled"));
        assert_eq!(out[0]["tool"]["name"], json!("read_file"));
        assert_eq!(proc.bubbles()[0]["thinkingDurationMs"], json!(10));
    }

    #[test]
    fn text_settles_open_thought_and_zero_duration_becomes_one() {
        let mut proc = SessionProcess::default();
        proc.apply(&Mapped::Thought("想".into()), 50);
        let settled = proc.apply(&Mapped::Text("答".into()), 50);
        assert_eq!(settled[0]["thinkingDurationMs"], json!(1));
    }

    #[test]
    fn turn_end_settles_the_trailing_thought_and_leaves_the_wait_tool() {
        let mut proc = SessionProcess::default();
        proc.apply(
            &Mapped::Tool {
                id: "w".into(),
                title: Some("linger__wait_for_user_input".into()),
                status: Some("pending".into()),
                file: None,
            },
            100,
        );
        proc.apply(&Mapped::Thought("收尾".into()), 200);
        assert!(proc.bubbles().iter().any(|bubble| {
            bubble.get("thinking").and_then(Value::as_str) == Some("收尾")
                && bubble.get("thinkingDurationMs").is_none()
        }));
        let settled = proc.apply(&Mapped::TurnEnd, 250);
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0]["thinking"], json!("收尾"));
        assert_eq!(settled[0]["thinkingDurationMs"], json!(50));
        let tool = proc
            .bubbles()
            .iter()
            .find(|bubble| bubble.get("tool").is_some())
            .expect("wait tool");
        assert_eq!(tool["tool"]["name"], json!("linger__wait_for_user_input"));
        assert_eq!(tool["tool"]["status"], json!("loading"));
    }

    #[test]
    fn a_network_retry_stays_loading_until_the_model_moves_on() {
        let mut proc = SessionProcess::default();
        let row = proc.apply(
            &Mapped::Retry {
                attempt: 2,
                max: 15,
                reason: "client error (Connect): tls handshake eof".into(),
            },
            100,
        );
        assert_eq!(row.len(), 1);
        assert_eq!(row[0]["tool"]["status"], json!("loading"));
        assert_eq!(
            row[0]["tool"]["name"],
            json!("正在重试 2/15：tls handshake eof")
        );
        let again = proc.apply(
            &Mapped::Retry {
                attempt: 3,
                max: 15,
                reason: "error decoding response body".into(),
            },
            200,
        );
        assert_eq!(again.len(), 1);
        assert_eq!(
            proc.bubbles()
                .iter()
                .filter(|bubble| bubble.get("tool").is_some())
                .count(),
            1,
            "同一轮重试只留一行"
        );
        let moved = proc.apply(&Mapped::Thought("接着写".into()), 300);
        assert_eq!(moved[0]["tool"]["status"], json!("completed"));
        assert!(moved
            .iter()
            .any(|bubble| bubble["thinking"] == json!("接着写")));
    }
}
