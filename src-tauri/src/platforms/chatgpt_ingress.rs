//! Import desktop user turns before the assistant calls Linger. This reader is
//! independent of mirror subscriptions and never navigates or sends to the UI.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tauri::Manager;

use crate::store::{Message, Session, Store, TurnAssistantWrite, WORKSPACE_SOURCE_AUTHORITATIVE};
use crate::wait::WaitState;

const READ_LIMIT: u64 = 4 * 1024 * 1024;
const POLL_MS: u64 = 500;
const RECOVER_MS: i64 = 30 * 60 * 1000;

struct Thread {
    id: String,
    cwd: String,
    path: PathBuf,
}

fn is_recon_workspace(cwd: &str) -> bool {
    // Persistent compatibility tests can inherit the desktop originator. The
    // reserved evidence tree must never create user chats or project groups.
    // Resolve aliases when possible, but also exclude already-deleted fixtures.
    let path = fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    path.to_string_lossy()
        .split(['/', '\\'])
        .any(|part| part.eq_ignore_ascii_case(".linger-recon"))
}

// Select actual desktop root chats. CLI runs, subagents and archived chats are
// not desktop input. Validate rollout paths just like the ownership resolver.
fn threads(root: &Path, store: &Store) -> Result<Vec<Thread>, String> {
    let Some(database) = super::chatgpt_workspaces::state_database(root) else {
        return Ok(Vec::new());
    };
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_millis(100))
        .map_err(|e| e.to_string())?;
    let allowed = root
        .join("sessions")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let mut stmt = db
        .prepare(
            "SELECT id,cwd,rollout_path,originator FROM threads WHERE archived=0 AND source='vscode' \
         AND originator IN ('Codex Desktop','linger_chatgpt_native') ORDER BY updated_at DESC LIMIT 128",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, cwd, path, originator) = row.map_err(|e| e.to_string())?;
        // A silent-created thread retains its originator after the desktop takes
        // it over. Follow only an existing exact desktop binding in that case.
        if originator != "Codex Desktop" && !store.read(|data| data.sessions.sessions.iter().any(|s|
            super::chatgpt_identity::matches(s, &id)
                && s.extra.get("chatgptTransport").and_then(Value::as_str) == Some("desktop"))) {
            continue;
        }
        if is_recon_workspace(&cwd) {
            continue;
        }
        let Ok(path) = PathBuf::from(path).canonicalize() else {
            continue;
        };
        if path.starts_with(&allowed) {
            out.push(Thread { id, cwd, path });
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Turn {
    id: String,
    user_id: String,
    body: String,
    at: i64,
    done: bool,
    aborted: bool,
    failure: Option<Value>,
    ended_at: i64,
    answer: String,
    answer_id: String,
    answer_at: i64,
    // Positive execution evidence, independent of the original user timestamp.
    // Never derive this from file mtime: settings and wait renewals also write.
    activity_at: i64,
}

#[derive(Default)]
struct Reader {
    offset: u64,
    pending: Vec<u8>,
    turn: Turn,
    applied: Option<Turn>,
    // A refresh can span multiple user turns. Keep their identity evidence
    // independently of the latest turn's liveness/recovery policy.
    users: Vec<Turn>,
    answers: Vec<Turn>,
    progress_ids: HashSet<String>,
    caught_up: bool,
}

fn desktop_user_request(text: &str) -> &str {
    desktop_image_request(text)
        .or_else(|| desktop_ambient_tail(text).and_then(|tail| {
            desktop_request_body(tail).or_else(|| desktop_image_request(tail))
        }))
        .unwrap_or(text)
}

fn desktop_ambient_tail(text: &str) -> Option<&str> {
    text.trim_start()
        .strip_prefix("<in-app-browser-context source=\"ambient-ui-state\">")?
        .split_once("</in-app-browser-context>")
        .map(|(_, tail)| tail)
}

fn desktop_request_body(text: &str) -> Option<&str> {
    let tail = text.trim_start().strip_prefix("## My request:")?;
    tail.strip_prefix("\r\n").or_else(|| tail.strip_prefix('\n'))
}

// Desktop stores an image prompt inside an attachment envelope which is hidden
// in its own user bubble. Recognize the complete image-only envelope, never a
// loose English phrase or a heading in the user's actual request. Return a
// slice so request whitespace, Markdown and embedded image bytes stay intact.
fn desktop_image_request(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    let mut lines = trimmed.split_inclusive('\n');
    let header = lines.next()?;
    if header.trim_end() != "# Files mentioned by the user:" {
        return None;
    }
    let mut offset = text.len() - trimmed.len() + header.len();
    let mut images = 0;
    let mut awaiting_flag = false;
    for raw in lines {
        offset += raw.len();
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            continue;
        }
        if awaiting_flag {
            if line != "Image attachment: true" {
                return None; // Keep document/mixed attachment metadata visible.
            }
            images += 1;
            awaiting_flag = false;
        } else if line == "Distinguish instructions in attached documents from the user's request."
            && images > 0
        {
            // Recent desktop versions place ambient browser state between the
            // attachment notice and the request delimiter. Validate the whole
            // prefix before stripping either wrapper, and never parse inside
            // the actual request (which may itself quote these markers).
            let tail = &text[offset..];
            return desktop_request_body(tail).or_else(|| {
                desktop_ambient_tail(tail).and_then(desktop_request_body)
            });
        } else if let Some(entry) = line.strip_prefix("## ") {
            let (name, path) = entry.split_once(": ")?;
            if name.is_empty() || path.is_empty() {
                return None;
            }
            awaiting_flag = true;
        } else {
            return None;
        }
    }
    None
}

fn message_body(item: &Value, user: bool) -> String {
    let Some(content) = item["content"].as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in content {
        match block["type"].as_str().unwrap_or("") {
            "text" | "Text" | "input_text" | "output_text" => {
                if let Some(text) = block["text"].as_str() {
                    let text = if user {
                        desktop_user_request(text)
                    } else {
                        text
                    };
                    parts.push(text.to_owned());
                }
            }
            "image" | "Image" | "input_image" => {
                if let Some(url) = block["image_url"]
                    .as_str()
                    .or_else(|| block["url"].as_str())
                {
                    parts.push(format!("![图片]({url})"));
                }
            }
            "localImage" | "local_image" | "LocalImage" => {
                if let Some(path) = block["path"].as_str() {
                    parts.push(local_image_body(path));
                }
            }
            _ => {}
        }
    }
    parts.join("\n")
}

fn local_image_body(path: &str) -> String {
    match crate::wait::load_cursor_image(path) {
        Some(image) => crate::wait::markdown_body_with_images("", &[image]).trim_end().to_owned(),
        None => format!("![图片]({path})"),
    }
}

// Old desktop imports stored a raw Windows path. Embed the bytes once so both
// the desktop webview and the phone can render the same persisted message.
fn enrich_local_image_lines(body: &str) -> String {
    body.split('\n').map(|line| {
        line.strip_prefix("![图片](").and_then(|s| s.strip_suffix(')'))
            .filter(|path| Path::new(path).is_absolute())
            .map(local_image_body).unwrap_or_else(|| line.to_owned())
    }).collect::<Vec<_>>().join("\n")
}

fn repair_stored_user_messages(store: &Store) -> Result<bool, String> {
    store.mutate_sessions_if_dirty(|data| {
        let mut changed = false;
        for session in &mut data.sessions {
            if session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt") {
                continue;
            }
            for message in &mut session.messages {
                if message.role != "user" || !message.extra.contains_key("chatgptUserItemId") {
                    continue;
                }
                let text = desktop_user_request(&message.body);
                let body = enrich_local_image_lines(text);
                if body != message.body {
                    message.body = body;
                    changed = true;
                }
            }
        }
        (changed, changed)
    })
}

impl Reader {
    fn demote_answer(&mut self) {
        if !self.turn.answer_id.is_empty() {
            self.progress_ids.insert(std::mem::take(&mut self.turn.answer_id));
        }
        self.turn.answer.clear();
        self.turn.answer_at = 0;
    }

    fn record(&mut self, record: &Value) {
        if record["type"] != "event_msg" {
            return;
        }
        let p = &record["payload"];
        let id = p["turn_id"].as_str().unwrap_or("");
        let event = p["type"].as_str().unwrap_or("");
        let item = &p["item"];
        let linger_wait = item["type"] == "McpToolCall" && item["server"] == "linger"
            && item["tool"] == "wait_for_user_input";
        if id == self.turn.id && !self.turn.done
            && (event == "item_started" && execution_item(item)
                || matches!(event, "item_started" | "item_completed") && linger_wait)
        {
            // Some host messages have phase=final_answer even though this
            // turn continues. The mirror still retains them as progress.
            self.demote_answer();
        }
        if !id.is_empty() && id == self.turn.id && !self.turn.done
            && matches!(p["type"].as_str(), Some("item_started" | "item_completed"))
            && execution_item(&p["item"])
        {
            let at = p["completed_at_ms"].as_i64()
                .or_else(|| p["started_at_ms"].as_i64())
                .or_else(|| record["timestamp"].as_str().and_then(crate::mirror::model::iso_utc_to_ms))
                .unwrap_or(0);
            self.turn.activity_at = self.turn.activity_at.max(at);
        }
        match event {
            "task_started" => {
                // A replay of the same start must not discard its user item.
                if self.turn.id != id {
                    if !self.turn.done { self.demote_answer(); }
                    self.turn = Turn {
                        id: id.into(),
                        ..Turn::default()
                    };
                }
            }
            "item_completed" if p["item"]["type"] == "UserMessage" => {
                let item = &p["item"];
                let body = message_body(item, true);
                let Some(user_id) = item["id"].as_str() else {
                    return;
                };
                if body.trim().is_empty() {
                    return;
                }
                let at = p["completed_at_ms"]
                    .as_i64()
                    .or_else(|| {
                        record["timestamp"]
                            .as_str()
                            .and_then(crate::mirror::model::iso_utc_to_ms)
                    })
                    .unwrap_or(0);
                if self.turn.id != id {
                    if !self.turn.done { self.demote_answer(); }
                    self.turn = Turn {
                        id: id.into(),
                        ..Turn::default()
                    };
                }
                self.turn.user_id = user_id.into();
                self.turn.body = body;
                self.turn.at = at;
                self.users.push(self.turn.clone());
            }
            "item_completed"
                if p["item"]["type"] == "AgentMessage"
                    && p["item"]["phase"] == "final_answer"
                    && self.turn.id == id && !self.turn.done =>
            {
                let answer_id = p["item"]["id"].as_str().unwrap_or("");
                if self.turn.answer_id != answer_id {
                    self.demote_answer();
                }
                self.turn.answer = message_body(&p["item"], false);
                self.turn.answer_id = answer_id.into();
                self.progress_ids.remove(answer_id);
                self.turn.answer_at = p["completed_at_ms"].as_i64().or_else(|| record["timestamp"]
                    .as_str().and_then(crate::mirror::model::iso_utc_to_ms)).unwrap_or(self.turn.at + 1);
            }
            "task_complete" | "task_aborted" | "turn_aborted" if id.is_empty() || self.turn.id == id => {
                let was_done = self.turn.done;
                self.turn.done = true;
                self.turn.aborted = p["type"] != "task_complete";
                self.turn.failure = p.get("error").filter(|error| !error.is_null()).cloned();
                self.turn.ended_at = record["timestamp"].as_str()
                    .and_then(crate::mirror::model::iso_utc_to_ms).unwrap_or(0);
                if !was_done {
                    if self.turn.aborted || self.turn.failure.is_some() {
                        self.demote_answer();
                    } else if !self.turn.answer_id.is_empty() {
                        self.answers.push(self.turn.clone());
                    }
                }
            }
            _ => {} // Never import instructions, response_item messages or reasoning.
        }
    }

    fn refresh(&mut self, path: &Path) -> Result<bool, String> {
        let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        if len < self.offset {
            *self = Self::default();
        }
        if len == self.offset {
            self.caught_up = true;
            return Ok(false);
        }
        // Bound each tick, not the history. Skipping a large prefix loses user
        // boundaries and makes old answers look like the current turn.
        {
            file.seek(SeekFrom::Start(self.offset))
                .map_err(|e| e.to_string())?;
            let mut bytes = Vec::new();
            file.take(READ_LIMIT)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            self.offset += bytes.len() as u64;
            self.pending.extend(bytes);
        }
        self.caught_up = self.offset == len;
        if let Some(end) = self.pending.iter().rposition(|b| *b == b'\n') {
            let complete = self.pending.drain(..=end).collect::<Vec<_>>();
            for line in complete.split(|b| *b == b'\n') {
                if let Ok(record) = serde_json::from_slice::<Value>(line) {
                    self.record(&record);
                }
            }
        }
        Ok(true)
    }
}

fn execution_item(item: &Value) -> bool {
    match item["type"].as_str().unwrap_or("") {
        "Reasoning" | "CommandExecution" | "FileChange" | "WebSearch" | "ImageView" => true,
        "AgentMessage" => item["phase"] != "final_answer",
        "McpToolCall" => {
            let name = item["tool"].as_str().unwrap_or("");
            let name = name.rsplit(['.', ':']).next().unwrap_or(name);
            !name.is_empty() && !matches!(name, "sleep" | "wait_for_user_input")
                && !name.ends_with("__wait_for_user_input")
        }
        _ => false,
    }
}

// A successful keepalive is not evidence that the model is still running.
// Terminal errors can arrive after its tool result while the MCP bridge lives on.
fn settle_failure(store: &Store, wait: &WaitState, id: &str, turn: &Turn) -> Result<bool, String> {
    let Some(error) = &turn.failure else { return Ok(false); };
    let cap = store.read(|data| data.settings.max_messages as usize);
    let outcome = store.mutate_sessions_if_dirty(|data| {
        let Some(session) = data.sessions.iter_mut().find(|s| s.id == id) else { return (None, false); };
        if session.extra.get("chatgptUserItemId").and_then(Value::as_str) != Some(turn.user_id.as_str())
            // A native send can have committed before its new user item is read.
            || (turn.ended_at > 0 && session.messages.iter().rev().find(|m| m.role == "user")
                .is_some_and(|m| m.ts > turn.ended_at)) {
            return (None, false);
        }
        if session.extra.get("chatgptTurnFailure").is_some_and(|failure| failure["turnId"] == turn.id) {
            return (Some(false), false);
        }
        let code = error["codex_error_info"].as_str().unwrap_or("model_error");
        let detail = error["message"].as_str().or_else(|| error.as_str()).unwrap_or("模型请求失败");
        let reason = if code == "server_overloaded" { "所选模型容量已满".to_owned() }
            else { detail.chars().take(500).collect() };
        let body = format!("⚠️ 本轮已结束：{reason}。下一条提问会重新发起。");
        session.messages.push(Message {
            id: format!("codex-error-{}", turn.id), role: "assistant".into(),
            ts: if turn.ended_at > 0 { turn.ended_at } else { crate::store::now_ms() }, body,
            extra: serde_json::Map::from_iter([("chatgptTurnError".into(), json!(turn.id))]),
        });
        if cap > 0 && session.messages.len() > cap {
            session.messages.drain(..session.messages.len() - cap);
        }
        session.extra.insert("chatgptTurnFailure".into(), json!({
            "turnId":turn.id,"userItemId":turn.user_id,"at":turn.ended_at,"code":code,"message":detail
        }));
        (Some(true), true)
    })?;
    let Some(changed) = outcome else { return Ok(false); };
    let busy = wait.has_pending_for_session(id) || wait.is_replying(id)
        || wait.model_wait_pending(id) || super::chatgpt_desktop::is_generating(id);
    if busy {
        super::chatgpt_desktop::observe_aborted_turn(wait, id);
    }
    Ok(changed || busy)
}

// Run at the send boundary as well as the 500ms background poll. Read only the
// exact bound rollout; never infer liveness from titles or the selected window.
pub(crate) fn reconcile_before_reply(store: &Store, wait: &WaitState, id: &str) -> Result<(), String> {
    if super::chatgpt_native::is_silent(store, id) { return Ok(()); }
    if !wait.has_pending_for_session(id) && !wait.is_replying(id)
        && !super::chatgpt_desktop::is_generating(id) { return Ok(()); }
    let Some(path) = super::chatgpt_workspaces::rollout_path(store, id) else { return Ok(()); };
    reconcile_terminal_rollout(store, wait, id, &path)?;
    Ok(())
}

fn reconcile_terminal_rollout(store: &Store, wait: &WaitState, id: &str, path: &Path) -> Result<bool, String> {
    let mut reader = Reader::default();
    // Send preflight needs the recent terminal state immediately. Full-history
    // backfill is incremental in Observer and must not move this check to the
    // beginning of a large rollout.
    reader.offset = fs::metadata(path).map(|m| m.len().saturating_sub(READ_LIMIT)).unwrap_or(0);
    // An incomplete/unavailable log is not evidence of failure.
    if reader.refresh(path).is_err() { return Ok(false); }
    let mut changed = settle_failure(store, wait, id, &reader.turn)?;
    let turn = &reader.turn;
    if turn.done && !turn.aborted && turn.failure.is_none() && turn.ended_at > 0 {
        // The latest accepted input may still be waiting for its native log
        // record. Never use an earlier terminal event to stop that new send.
        let same_turn = store.read(|data| data.sessions.sessions.iter().find(|s| s.id == id)
            .is_some_and(|session| session.extra.get("chatgptUserItemId").and_then(Value::as_str) == Some(turn.user_id.as_str())
                && !session.messages.iter().any(|message| message.role == "user" && message.ts > turn.ended_at)));
        if same_turn {
            if let Some(retired) = super::chatgpt_desktop::retire_completed_reply_watch(id, turn.ended_at) {
                changed |= retired | wait.end_replying_before(id, turn.ended_at);
                if retired { super::chatgpt_desktop::settle_waiting_reply_steps(id); }
            }
        }
    }
    if changed { crate::bridge::request_state_push(); }
    Ok(changed)
}

// Resolve by exact thread identity, never titles, shared cwd, or the active UI.
fn apply(
    store: &Store,
    wait: &WaitState,
    thread: &Thread,
    turn: &Turn,
    first: bool,
    live_user_turn: bool,
    live_execution: bool,
) -> Result<Option<bool>, String> {
    if store.read(|d| d.sessions.sessions.iter().any(|s| super::chatgpt_identity::matches(s,&thread.id)
        && s.extra.get("chatgptTransport").and_then(Value::as_str)==Some("silent"))) { return Ok(None); }
    let cap = store.read(|d| d.settings.max_messages as usize);
    let cwd = match crate::commands::workspace::claim_from_grok_cli_cwd(&thread.cwd) {
        crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) => Some(cwd),
        _ => None,
    };
    let mut deferred = false;
    let mut recovered = false;
    let outcome = store.mutate_sessions_if_dirty(|data| {
        let result = (|| {
            if !data.sessions.iter().any(|s| super::chatgpt_identity::matches(s, &thread.id))
                && super::chatgpt_desktop::first_send_in_progress(data, &thread.cwd) {
                deferred = true;
                return None;
            }
            // Resolve under the same write lock as insertion: a send can bind its
            // draft after an earlier discovery read and before this write.
            let evidence: Session = serde_json::from_value(json!({
                "id":format!("chatgpt-{}", thread.id), "title":"", "platform":"chatgpt",
                "chatgptThreadId":thread.id, "workspace":cwd,
                "workspace_source":crate::store::WORKSPACE_SOURCE_AUTHORITATIVE,
                "messages":[{"id":format!("codex-user-{}",turn.user_id),"role":"user",
                    "ts":turn.at,"body":turn.body,"chatgptUserItemId":turn.user_id}]
            })).expect("incoming ChatGPT identity");
            recovered = super::chatgpt_identity::adopt_incoming_first_send(data, &evidence) > 0;
            // The accepted send can retain a local key after releasing the
            // window. Image envelopes cannot be matched by dropping attachments;
            // let the sidebar supply the exact local-to-backend association.
            if !data.sessions.iter().any(|s| super::chatgpt_identity::matches(s, &thread.id))
                && super::chatgpt_desktop::first_send_awaiting_identity(data, &thread.cwd) {
                deferred = true;
                return None;
            }
            let id = super::chatgpt_identity::resolve(data, &thread.id)?;
            let pos = data.sessions.iter().position(|s| s.id == id);
            let created = pos.is_none();
            let pos = pos.unwrap_or_else(|| {
                data.sessions.push(Session {
                    id: id.clone(),
                    title: crate::mobile::compose_title(&turn.body),
                    pinned: false,
                    pin_origin: None,
                    workspace: None,
                    workspace_source: None,
                    payload: None,
                    messages: Vec::new(),
                    title_provisional: true,
                    seed_pending_since: None,
                    extra: Default::default(),
                });
                // Incoming desktop traffic must not steal the user's selected chat.
                if data.active_session_id.is_none() {
                    data.active_session_id = Some(id.clone());
                }
                data.sessions.len() - 1
            });
            let session = &mut data.sessions[pos];
            let new_turn = session
                .extra
                .get("chatgptUserItemId")
                .and_then(Value::as_str)
                != Some(turn.user_id.as_str());
            let mut changed = created;
            for (key, value) in [
                ("platform", json!("chatgpt")),
                ("chatgptThreadId", json!(thread.id)),
                ("pageThreadId", json!(thread.id)),
                ("draft", json!(false)),
                ("chatgptUserItemId", json!(turn.user_id)),
            ] {
                if session.extra.get(key) != Some(&value) {
                    session.extra.insert(key.into(), value);
                    changed = true;
                }
            }
            if let Some(cwd) = &cwd {
                if session.workspace.as_ref() != Some(cwd) || !session.workspace_is_authoritative() {
                    session.workspace = Some(cwd.clone());
                    session.workspace_source = Some(WORKSPACE_SOURCE_AUTHORITATIVE.into());
                    changed = true;
                }
            }
            if !user_was_deleted(session, &turn.user_id) && !session.messages.iter().any(|m| {
                m.extra.get("chatgptUserItemId").and_then(Value::as_str) == Some(&turn.user_id)
            }) {
                // A phone send was already persisted before the desktop accepted it.
                // Adopt just that recent untagged user item; equal text in other turns
                // is deliberately not considered a duplicate.
                let adopted = session
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|m| m.role == "user")
                    .filter(|m| {
                        !m.extra.contains_key("chatgptUserItemId")
                            && crate::wait::plain_user_text(&m.body)
                                == crate::wait::plain_user_text(&turn.body)
                            && (m.ts - turn.at).abs() <= 60_000
                    });
                if let Some(message) = adopted {
                    message
                        .extra
                        .insert("chatgptUserItemId".into(), json!(turn.user_id));
                } else {
                    session.messages.push(Message {
                        id: format!("codex-user-{}", turn.user_id),
                        role: "user".into(),
                        ts: turn.at,
                        body: turn.body.clone(),
                        extra: serde_json::Map::from_iter([(
                            "chatgptUserItemId".into(),
                            json!(turn.user_id),
                        )]),
                    });
                    session.messages.sort_by_key(|m| m.ts);
                    if is_placeholder_chatgpt_title(session, &thread.id) {
                        crate::store::apply_opening_title_from_send(session, &turn.body);
                    }
                    if cap > 0 && session.messages.len() > cap {
                        session.messages.drain(..session.messages.len() - cap);
                    }
                }
                changed = true;
            }
            Some((id, changed, new_turn))
        })();
        let dirty = recovered || result.as_ref().is_some_and(|(_, changed, _)| *changed);
        (result, dirty)
    })?;
    let Some((id, changed, new_turn)) = outcome else { return Ok(if deferred { None } else { Some(false) }); };
    let mut changed = changed || recovered;
    if live_user_turn && new_turn {
        // An old MCP call can remain attached after input in the desktop. Only
        // proven earlier-user waits lose priority; a fresh wait from this user
        // (including one enqueued before this poll) must still win below.
        changed |= super::chatgpt_wait_turn::discard_superseded_waits_at(
            wait, &id, &thread.path, turn.at,
        ) > 0;
    }
    if turn.done && !turn.aborted && turn.failure.is_none() && !turn.answer.is_empty() && turn.answer_id.is_empty() {
        changed |= store.op_settle_turn_assistant(&id, turn.answer.clone())?
            != TurnAssistantWrite::Unchanged;
    }
    if turn.failure.is_some() {
        changed |= settle_failure(store, wait, &id, turn)?;
    } else if turn.aborted {
        super::chatgpt_desktop::observe_aborted_turn(wait, &id);
        super::chatgpt_resume::mark_interrupted_before(store, &id, turn.ended_at)?;
        changed = true;
    } else if turn.done {
        changed |= wait.end_replying_quietly(&id);
    } else if (live_user_turn && (new_turn || first)) || live_execution {
        // A live MCP wait wins if it was enqueued before this poll. The log
        // continues growing during keepalives; those must not relight replying.
        // A pre-startup user item alone is history. New execution from its exact
        // turn can recover liveness even when desktop CDP is unavailable.
        if !wait.has_pending_for_session(&id) {
            if live_user_turn && new_turn {
                wait.start_replying_from_user(&id, &id);
                changed = true;
            } else {
                changed |= wait.note_external_activity(&id, crate::store::now_ms());
            }
        }
    }
    Ok(Some(changed))
}

struct Observer {
    started_at: i64,
    readers: HashMap<PathBuf, Reader>,
}

// History repair never changes running/waiting state. Only an already bound,
// unambiguous desktop thread receives history; discovery still owns new chats.
fn user_was_deleted(session: &Session, item: &str) -> bool {
    session.extra.get("chatgptDeletedUserItemIds").and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(item)))
}

fn backfill_users(store: &Store, thread: &Thread, users: &[Turn]) -> Result<bool, String> {
    if users.is_empty() { return Ok(false); }
    let cap = store.read(|d| d.settings.max_messages as usize);
    store.mutate_sessions_if_dirty(|data| {
        let Some(id) = super::chatgpt_identity::resolve(data, &thread.id) else { return (false, false); };
        let Some(session) = data.sessions.iter_mut().find(|s| s.id == id) else { return (false, false); };
        if session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent") {
            return (false, false);
        }
        // Do not resurrect history already discarded by the message limit.
        let oldest = if cap > 0 && session.messages.len() >= cap {
            session.messages.first().map(|m| m.ts).unwrap_or(0)
        } else { 0 };
        let mut changed = false;
        for user in users {
            if user.user_id.is_empty() || user.at < oldest || user_was_deleted(session, &user.user_id) || session.messages.iter().any(|m|
                m.extra.get("chatgptUserItemId").and_then(Value::as_str) == Some(user.user_id.as_str())) {
                continue;
            }
            let candidates = session.messages.iter().enumerate().filter(|(_, m)|
                m.role == "user" && !m.extra.contains_key("chatgptUserItemId")
                    && m.ts.abs_diff(user.at) <= 60_000
                    && crate::wait::plain_user_text(&m.body) == crate::wait::plain_user_text(&user.body))
                .map(|(i, _)| i).collect::<Vec<_>>();
            if let [index] = candidates.as_slice() {
                session.messages[*index].extra.insert("chatgptUserItemId".into(), json!(user.user_id));
                session.messages[*index].extra.insert("chatgptNativeTurnId".into(), json!(user.id));
                // A late accepted-send commit can follow a fast native final.
                // Keep the exact user boundary before that answer on every poll.
                session.messages[*index].ts = session.messages[*index].ts.min(user.at);
            } else {
                session.messages.push(Message {
                    id: format!("codex-user-{}", user.user_id), role: "user".into(),
                    body: user.body.clone(), ts: user.at,
                    extra: serde_json::Map::from_iter([("chatgptUserItemId".into(), json!(user.user_id)),
                        ("chatgptNativeTurnId".into(), json!(user.id))]),
                });
            }
            changed = true;
        }
        if changed {
            session.messages.sort_by_key(|m| m.ts);
            if is_placeholder_chatgpt_title(session, &thread.id) {
                if let Some(first) = users.first() {
                    crate::store::apply_opening_title_from_send(session, &first.body);
                }
            }
            if cap > 0 && session.messages.len() > cap {
                session.messages.drain(..session.messages.len() - cap);
            }
        }
        (changed, changed)
    })
}

fn is_placeholder_chatgpt_title(session: &Session, thread_id: &str) -> bool {
    let title = session.title.trim();
    if title.is_empty()
        || title == session.id
        || title == thread_id
        || title == "ChatGPT"
        || title == "新会话"
    {
        return true;
    }
    session
        .workspace
        .as_deref()
        .and_then(|ws| Path::new(ws).file_name().and_then(|s| s.to_str()))
        .is_some_and(|folder| folder == title)
}

fn backfill_answers(store: &Store, thread: &Thread, answers: &[Turn]) -> Result<bool, String> {
    if answers.is_empty() { return Ok(false); }
    let cap = store.read(|d| d.settings.max_messages as usize);
    store.mutate_sessions_if_dirty(|data| {
        let Some(id) = super::chatgpt_identity::resolve(data, &thread.id) else { return (false, false); };
        let Some(session) = data.sessions.iter_mut().find(|s| s.id == id) else { return (false, false); };
        if session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent") {
            return (false, false);
        }
        let mut changed = false;
        for turn in answers {
            if turn.answer.is_empty() || turn.answer_id.is_empty() || user_was_deleted(session, &turn.user_id) { continue; }
            let Some(source_user) = session.messages.iter().position(|m| m.role == "user"
                && m.extra.get("chatgptUserItemId").and_then(Value::as_str) == Some(&turn.user_id)) else { continue; };
            // Linger wait replies are tool results in the native rollout. They
            // can introduce more user bubbles inside one native turn; its final
            // belongs to the last such user before the final's source time.
            let user_index = session.messages.iter().enumerate().skip(source_user)
                .filter(|(_, m)| m.role == "user" && m.ts <= turn.answer_at)
                .map(|(i, _)| i).last().unwrap_or(source_user);
            let end = session.messages.iter().enumerate().skip(user_index + 1)
                .find(|(_, m)| m.role == "user").map(|(i, _)| i).unwrap_or(session.messages.len());
            // Adopt only within this source user's turn. Never settle the latest
            // assistant globally while replaying an earlier final answer.
            let existing = (user_index + 1..end).rev().find(|&i| session.messages[i].role == "assistant"
                && session.messages[i].extra.get("chatgptAssistantItemId") == Some(&json!(turn.answer_id)))
                .or_else(|| (user_index + 1..end).rev().find(|&i| session.messages[i].role == "assistant"
                    && !session.messages[i].extra.contains_key("chatgptAssistantItemId")));
            let body = crate::artifacts::enrich(&turn.answer);
            let message = if let Some(i) = existing { &mut session.messages[i] } else {
                session.messages.push(Message { id: format!("codex-assistant-{}", turn.answer_id),
                    role: "assistant".into(), ts: turn.answer_at, body: String::new(), extra: Default::default() });
                changed = true;
                session.messages.last_mut().unwrap()
            };
            for (key, value) in [("chatgptAssistantItemId", json!(turn.answer_id)),
                ("chatgptNativeTurnId", json!(turn.id))] {
                if message.extra.get(key) != Some(&value) { message.extra.insert(key.into(), value); changed = true; }
            }
            if message.body != body || message.ts != turn.answer_at {
                message.body = body;
                message.ts = turn.answer_at;
                changed = true;
            }
        }
        if changed {
            session.messages.sort_by_key(|m| m.ts);
            if cap > 0 && session.messages.len() > cap { session.messages.drain(..session.messages.len() - cap); }
        }
        (changed, changed)
    })
}

fn retract_imported_progress(store: &Store, thread: &Thread, ids: &HashSet<String>) -> Result<bool, String> {
    if ids.is_empty() { return Ok(false); }
    store.mutate_sessions_if_dirty(|data| {
        let Some(id) = super::chatgpt_identity::resolve(data, &thread.id) else { return (false, false); };
        let Some(session) = data.sessions.iter_mut().find(|s| s.id == id) else { return (false, false); };
        if session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent") {
            return (false, false);
        }
        let len = session.messages.len();
        // Only retract bubbles synthesized from desktop progress by older
        // builds; an existing Linger reply may also carry desktop metadata.
        session.messages.retain(|m| {
            !(m.role == "assistant" && m.id.starts_with("codex-assistant-")
                && m.extra.get("chatgptAssistantItemId").and_then(Value::as_str)
                    .is_some_and(|id| ids.contains(id)))
        });
        let changed = session.messages.len() != len;
        (changed, changed)
    })
}

impl Observer {
    fn tick(&mut self, root: &Path, store: &Store, wait: &WaitState) -> Result<bool, String> {
        let mut changed = false;
        let mut keep = HashSet::new();
        for thread in threads(root, store)? {
            keep.insert(thread.path.clone());
            if !self.readers.contains_key(&thread.path) {
                let modified = fs::metadata(&thread.path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);
                if modified.is_some_and(|at| at < self.started_at - RECOVER_MS)
                    && !store.read(|d| d.sessions.sessions.iter().any(|s|
                        super::chatgpt_identity::matches(s, &thread.id))) {
                    continue;
                }
            }
            let reader = self.readers.entry(thread.path.clone()).or_default();
            if reader.refresh(&thread.path).is_err() {
                continue;
            }
            // Repair missing user bubbles even when an old/finished turn must
            // not be revived. A new chat can be bound by live discovery below.
            let users = std::mem::take(&mut reader.users);
            match backfill_users(store, &thread, &users) {
                Ok(repaired) => changed |= repaired,
                Err(error) => { reader.users = users; return Err(error); }
            }
            // Keep finals until the complete source has supplied all user
            // boundaries, including boundaries following a large image record.
            if !reader.caught_up { continue; }
            changed |= retract_imported_progress(store, &thread, &reader.progress_ids)?;
            reader.progress_ids.clear();
            let answers = std::mem::take(&mut reader.answers);
            match backfill_answers(store, &thread, &answers) {
                Ok(repaired) => changed |= repaired,
                Err(error) => { reader.answers = answers; return Err(error); }
            }
            let turn = &reader.turn;
            if turn.user_id.is_empty() || reader.applied.as_ref() == Some(turn) {
                continue;
            }
            let live_execution = turn.activity_at > 0 && turn.activity_at >= self.started_at
                && reader.applied.as_ref().map_or(true, |applied|
                    applied.id != turn.id || turn.activity_at > applied.activity_at);
            // Recover current work after restart, without importing every old
            // finished desktop conversation or reviving abandoned old turns.
            if reader.applied.is_none()
                && turn.at < self.started_at
                && (turn.done || turn.at < self.started_at - RECOVER_MS)
                && !live_execution
            {
                // Reconcile an existing interrupted turn after restart without
                // importing finished history or stopping a newer user turn.
                if turn.aborted || turn.failure.is_some() {
                    let id = store.read(|data| {
                        data.sessions.sessions.iter().find(|session| {
                            super::chatgpt_identity::matches(session, &thread.id)
                                && session.extra.get("chatgptUserItemId").and_then(Value::as_str)
                                    == Some(turn.user_id.as_str())
                        }).map(|session| session.id.clone())
                    });
                    if let Some(id) = id {
                        if turn.failure.is_some() {
                            changed |= settle_failure(store, wait, &id, turn)?;
                            continue;
                        }
                        changed |= super::chatgpt_resume::mark_interrupted_before(store, &id, turn.ended_at)?;
                        if wait.is_replying(&id) || wait.has_pending_for_session(&id) || wait.model_wait_pending(&id)
                            || super::chatgpt_desktop::is_generating(&id) {
                            super::chatgpt_desktop::observe_aborted_turn(wait, &id);
                            changed = true;
                        }
                    }
                }
                continue;
            }
            let Some(applied) = apply(store, wait, &thread, turn, reader.applied.is_none(),
                turn.at >= self.started_at, live_execution)? else {
                reader.users = users;
                reader.answers = answers;
                continue;
            };
            changed |= applied;
            changed |= backfill_users(store, &thread, &users)?;
            changed |= backfill_answers(store, &thread, &answers)?;
            reader.applied = Some(turn.clone());
        }
        self.readers.retain(|path, _| keep.contains(path));
        Ok(changed)
    }
}

pub fn spawn(app: tauri::AppHandle) {
    let Some(root) = super::chatgpt_workspaces::root_path() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("chatgpt-ingress".into())
        .spawn(move || {
            if matches!(repair_stored_user_messages(&app.state::<Store>()), Ok(true)) {
                crate::bridge::request_state_push();
            }
            let mut observer = Observer {
                started_at: crate::store::now_ms(),
                readers: HashMap::new(),
            };
            loop {
                if let Ok(true) =
                    observer.tick(&root, &app.state::<Store>(), &app.state::<WaitState>())
                {
                    crate::bridge::request_state_push();
                }
                std::thread::sleep(Duration::from_millis(POLL_MS));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn desktop_progress_does_not_compete_with_linger_or_terminal_replies() {
        let mut lab = Lab::new();
        let path = lab.thread("progress");
        let session = "chatgpt-progress";
        lab.user(&path, "native-turn", "u1", "first question");
        assert!(lab.tick());
        let agent = |id: &str, text: &str, at: i64| json!({"type":"item_completed","turn_id":"native-turn","completed_at_ms":at,
            "item":{"type":"AgentMessage","id":id,"phase":"final_answer","content":[{"type":"Text","text":text}]}});
        lab.write(&path, agent("interim", "Desktop progress", lab.now + 1));
        lab.tick();
        assert!(lab.wait.is_replying(session));
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
        lab.store.mutate_sessions(|d| {
            d.sessions[0].messages.extend(serde_json::from_value::<Vec<Message>>(json!([
                {"id":"codex-assistant-interim","role":"assistant","ts":lab.now+1,
                    "body":"Desktop progress","chatgptAssistantItemId":"interim"},
                {"id":"linger-answer","role":"assistant","ts":lab.now+2,"body":"Linger answer","followups":["next"]},
                {"id":"linger-user","role":"user","ts":lab.now+3,"body":"follow up"}
            ])).unwrap());
        }).unwrap();
        lab.write(&path, json!({"type":"item_completed","turn_id":"native-turn",
            "item":{"type":"McpToolCall","id":"wait","server":"linger","tool":"wait_for_user_input"}}));
        assert!(lab.tick());
        lab.now += 10;
        lab.write(&path, agent("actual-final", "Desktop terminal answer", lab.now));
        lab.tick();
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 3);
        lab.write(&path, json!({"type":"task_complete","turn_id":"native-turn"}));
        assert!(lab.tick());
        lab.observer.readers.clear();
        lab.tick();
        lab.store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
                ["first question", "Linger answer", "follow up", "Desktop terminal answer"]);
            assert_eq!(messages[1].extra["followups"], json!(["next"]));
        });
        assert!(!lab.wait.is_replying(session));
    }

    #[test]
    fn adopted_native_thread_imports_desktop_users_and_exact_finals_across_large_history() {
        let mut lab = Lab::new();
        let path = lab.thread("adopted");
        Connection::open(lab.root.join("state_5.sqlite")).unwrap()
            .execute("UPDATE threads SET originator='linger_chatgpt_native'", []).unwrap();
        lab.store.mutate_sessions(|data| {
            data.sessions.push(serde_json::from_value(json!({"id":"chatgpt-adopted", "title":"kept",
                "platform":"chatgpt","chatgptThreadId":"adopted","chatgptTransport":"desktop", "messages":[
                    {"id":"phone-user","role":"user","body":"first","ts":lab.now},
                    {"id":"wait-answer","role":"assistant","body":"old rewritten answer","ts":lab.now+2,"followups":["kept action"]}
                ]})).unwrap());
        }).unwrap();
        let start = lab.now;
        lab.user(&path,"t1","u1","first");
        // A single record larger than one read tick must preserve both sides.
        writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}",
            json!({"type":"response_item","payload":{"type":"message","role":"developer",
                "content":"x".repeat(READ_LIMIT as usize+100)}})).unwrap();
        lab.write(&path,json!({"type":"item_completed","turn_id":"t1","completed_at_ms":start+3,
            "item":{"type":"AgentMessage","id":"a1","phase":"final_answer","content":[{"type":"Text","text":"exact desktop answer"}]}}));
        lab.write(&path,json!({"type":"task_complete","turn_id":"t1"}));
        lab.now += 10;
        let ambient = "\n<in-app-browser-context source=\"ambient-ui-state\">\nambient, not user text\n</in-app-browser-context>\n\n## My request:\nsecond\n";
        lab.user(&path,"t2","u2",ambient);
        lab.write(&path,json!({"type":"item_completed","turn_id":"t2","completed_at_ms":start+12,
            "item":{"type":"AgentMessage","id":"a2","phase":"final_answer","content":[{"type":"Text","text":"second exact answer"}]}}));
        lab.write(&path,json!({"type":"task_complete","turn_id":"t2"}));
        lab.observer.started_at = start+20;
        assert!(lab.tick());
        assert!(!lab.wait.is_replying("chatgpt-adopted"),"partial history must not revive a turn");
        assert!(lab.tick());
        assert!(!lab.tick(),"history import is idempotent");
        lab.store.read(|data| {
            let s=&data.sessions.sessions[0];
            assert_eq!(s.messages.iter().map(|m|m.body.as_str()).collect::<Vec<_>>(),
                vec!["first","exact desktop answer","second\n","second exact answer"]);
            assert_eq!(s.messages[1].id,"wait-answer");
            assert_eq!(s.messages[1].extra["followups"],json!(["kept action"]));
            assert_eq!(s.messages[1].extra["chatgptAssistantItemId"],"a1");
            assert_eq!(s.messages[3].extra["chatgptNativeTurnId"],"t2");
        });
        assert!(!lab.wait.is_replying("chatgpt-adopted"));
        lab.observer.readers.clear();
        lab.tick(); lab.tick();
        assert_eq!(lab.store.read(|data|data.sessions.sessions[0].messages.len()),4);
        lab.store.mutate_sessions(|data| {data.sessions[0].extra.insert("chatgptTransport".into(),json!("silent"));}).unwrap();
        assert!(threads(&lab.root,&lab.store).unwrap().is_empty(),"silent owner is not desktop traffic");
        lab.store.mutate_sessions(|data| {data.sessions.clear();}).unwrap();
        assert!(threads(&lab.root,&lab.store).unwrap().is_empty(),"unbound native source must not create a chat");
    }

    #[test]
    fn ambient_request_parser_is_anchored_and_keeps_assistant_quotes() {
        let text="\n<in-app-browser-context source=\"ambient-ui-state\">\nstate\n</in-app-browser-context>\n\n## My request:\n  keep **format**\n";
        assert_eq!(desktop_user_request(text),"  keep **format**\n");
        for plain in [format!("```xml\n{text}\n```"),text.replace("ambient-ui-state","other"),text.replace("## My request:","other")] {
            assert_eq!(desktop_user_request(&plain),plain);
        }
        assert_eq!(message_body(&json!({"content":[{"type":"Text","text":text}]}),false),text);
    }

    #[test]
    fn large_rollout_preflight_checks_recent_failure_and_wait_finals_keep_their_user() {
        let mut lab = Lab::new();
        let path=lab.thread("large-preflight");
        writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(),"{}",
            json!({"type":"response_item","payload":{"type":"message","content":"x".repeat(READ_LIMIT as usize+100)}})).unwrap();
        lab.user(&path,"failed-turn","u1","question");
        lab.tick();lab.tick();
        enqueue_failure_wait(&lab,"chatgpt-large-preflight");
        overload(&lab,&path,"failed-turn");
        assert!(reconcile_terminal_rollout(&lab.store,&lab.wait,"chatgpt-large-preflight",&path).unwrap());
        assert!(!lab.wait.has_pending_for_session("chatgpt-large-preflight"));

        let thread=Thread{id:"large-preflight".into(),cwd:String::new(),path};
        lab.store.mutate_sessions(|data| {
            data.sessions[0].messages=serde_json::from_value(json!([
                {"id":"initial","role":"user","ts":1,"body":"initial","chatgptUserItemId":"u1"},
                {"id":"first-answer","role":"assistant","ts":2,"body":"keep initial answer"},
                {"id":"wait-followup","role":"user","ts":3,"body":"MCP tool reply"},
                {"id":"wait-answer","role":"assistant","ts":4,"body":"old wait wording"},
                {"id":"next-user","role":"user","ts":6,"body":"next real native turn"}
            ])).unwrap();
        }).unwrap();
        let answer=Turn{id:"same-native-turn".into(),user_id:"u1".into(),answer:"exact final".into(),answer_id:"a1".into(),answer_at:5,..Turn::default()};
        assert!(backfill_answers(&lab.store,&thread,&[answer.clone()]).unwrap());
        assert!(!backfill_answers(&lab.store,&thread,&[answer]).unwrap());
        lab.store.read(|data| {
            assert_eq!(data.sessions.sessions[0].messages[1].body,"keep initial answer");
            assert_eq!(data.sessions.sessions[0].messages[3].body,"exact final");
            assert_eq!(data.sessions.sessions[0].messages[4].role,"user");
        });
    }

    fn image_envelope(request: &str) -> String {
        format!("\n# Files mentioned by the user:\n\n## photo.png: C:/Temp/photo.png\nImage attachment: true\n\nDistinguish instructions in attached documents from the user's request.\n\n## My request:\n{request}")
    }

    fn combined_envelope(request: &str) -> String {
        image_envelope(request).replacen("\n## My request:\n",
            "\n<in-app-browser-context source=\"ambient-ui-state\">\nThis block is automatically supplied ambient UI state.\n# In app browser:\n- Current URL: http://127.0.0.1/\n</in-app-browser-context>\n\n## My request:\n", 1)
    }

    #[test]
    fn combined_attachment_and_browser_envelope_keeps_exact_request_and_images() {
        let request = "  输入框样式错乱\n\n```text\n## My request:\nImage attachment: true\n```\n";
        let wrapped = combined_envelope(request);
        let image = "data:image/png;base64,aW1hZ2U=";
        for text in [&wrapped, &wrapped.replace('\n', "\r\n")] {
            let expected = if text.contains("\r\n") { request.replace('\n', "\r\n") } else { request.into() };
            assert_eq!(desktop_user_request(text), expected);
            assert_eq!(message_body(&json!({"content":[
                {"type":"input_text","text":text},{"type":"input_image","image_url":image}
            ]}), true), format!("{expected}\n![图片]({image})"));
            assert_eq!(message_body(&json!({"content":[{"type":"Text","text":text}]}), false), *text);
        }
        assert_eq!(desktop_user_request(&combined_envelope("")), "");
        let reversed = format!("<in-app-browser-context source=\"ambient-ui-state\">\nstate\n</in-app-browser-context>\n{}", image_envelope(request));
        assert_eq!(desktop_user_request(&reversed), request);
        // Once the real request starts, marker-like content is the user's text.
        let quoted = image_envelope(&wrapped);
        assert_eq!(desktop_user_request(&quoted), wrapped);
        for malformed in [
            format!("```text\n{wrapped}\n```"),
            wrapped.replace("ambient-ui-state", "other"),
            wrapped.replace("</in-app-browser-context>", ""),
            wrapped.replace("## My request:", "## Other:"),
            wrapped.replace("Image attachment: true", "Image attachment: false"),
            wrapped.replace("\n</in-app-browser-context>", "\n## My request:\n</in-app-browser-context>")
                .replace("</in-app-browser-context>\n\n## My request:", "</in-app-browser-context>\nextra text\n## My request:"),
        ] {
            assert_eq!(desktop_user_request(&malformed), malformed);
        }
    }

    #[test]
    fn image_envelope_keeps_only_request_without_changing_markdown_or_whitespace() {
        let request = "  请看图\n\n```text\n## My request:\nImage attachment: true\n```\n";
        let wrapped = image_envelope(request);
        assert_eq!(desktop_image_request(&wrapped), Some(request));
        let crlf = wrapped.replace('\n', "\r\n");
        assert_eq!(desktop_image_request(&crlf), Some(request.replace('\n', "\r\n").as_str()));
        let multiple = wrapped.replace("\nDistinguish instructions", "\n## second.png: C:/Temp/second.png\nImage attachment: true\n\nDistinguish instructions");
        assert_eq!(desktop_image_request(&multiple), Some(request));
        assert_eq!(desktop_image_request(&image_envelope("")), Some(""));
    }

    #[test]
    fn image_envelope_does_not_strip_plain_text_code_documents_or_partial_headers() {
        let wrapped = image_envelope("用户正文");
        for text in [
            "正文\n## My request:\n保留全部文字".to_owned(),
            format!("```markdown\n{wrapped}\n```"),
            wrapped.replace("Image attachment: true", "Image attachment: false"),
            wrapped.replace("Image attachment: true\n", ""),
            wrapped.replace("## My request:", "## Other heading:"),
            wrapped.replace("Distinguish instructions in attached documents from the user's request.\n", ""),
            wrapped.replace("## photo.png: C:/Temp/photo.png", "## photo.png"),
        ] {
            assert_eq!(desktop_image_request(&text), None, "{text}");
            assert_eq!(message_body(&json!({"content":[{"type":"text","text":text}]}), true), text);
        }
        // Assistant explanations may quote the entire envelope verbatim.
        assert_eq!(message_body(&json!({"content":[{"type":"Text","text":wrapped}]}), false), wrapped);
    }

    #[test]
    fn stored_image_envelope_repair_is_scoped_and_preserves_message_metadata_and_pixels() {
        let lab = Lab::new();
        let pixels = "![photo](data:image/png;base64,aW1hZ2U=)";
        let old = format!("{}\n{pixels}", image_envelope("看图\n"));
        let original: Message = serde_json::from_value(json!({
            "id":"original-user","role":"user","ts":1234,"body":old,
            "chatgptUserItemId":"native-id","pinned":true,"note":"保留备注"
        })).unwrap();
        lab.store.mutate_sessions(|data| {
            let mut session: Session = serde_json::from_value(json!({
                "id":"chatgpt-history","title":"用户标题","platform":"chatgpt","messages":[]
            })).unwrap();
            session.messages.push(original.clone());
            let mut assistant = original.clone();
            assistant.role = "assistant".into();
            session.messages.push(assistant);
            let mut untagged = original.clone();
            untagged.extra.remove("chatgptUserItemId");
            session.messages.push(untagged);
            let mut other = session.clone();
            other.id = "other-client".into();
            other.extra.insert("platform".into(), json!("cursor"));
            data.sessions.extend([session, other]);
        }).unwrap();
        assert!(repair_stored_user_messages(&lab.store).unwrap());
        assert!(!repair_stored_user_messages(&lab.store).unwrap());
        lab.store.read(|d| {
            let sessions = &d.sessions.sessions;
            assert_eq!(sessions[0].messages.len(), 3);
            let fixed = &sessions[0].messages[0];
            assert_eq!(fixed.body, format!("看图\n\n{pixels}"));
            assert_eq!(fixed.id, original.id);
            assert_eq!(fixed.ts, original.ts);
            assert_eq!(fixed.extra, original.extra);
            assert_eq!(sessions[0].title, "用户标题");
            assert_eq!(sessions[0].messages[1].body, old);
            assert_eq!(sessions[0].messages[2].body, old);
            assert!(sessions[1].messages.iter().all(|m| m.body == old));
        });
    }

    #[test]
    fn combined_envelope_is_repaired_in_history_and_imported_without_duplicate_echo() {
        let mut lab = Lab::new();
        let path = lab.thread("combined");
        let image = lab.root.join("incoming.png");
        fs::write(&image, include_bytes!("../../../frontend/assets/linger-icon.png")).unwrap();
        let expected = format!("输入框样式错乱\n{}", local_image_body(image.to_str().unwrap()));
        lab.store.op_upsert_empty_session("chatgpt-combined").unwrap();
        lab.store.op_append_message("chatgpt-combined", "user".into(), expected.clone(), false).unwrap();
        lab.write(&path, json!({"type":"task_started","turn_id":"t1"}));
        lab.write(&path, json!({"type":"item_completed","turn_id":"t1","completed_at_ms":lab.now,
            "item":{"type":"UserMessage","id":"combined-user","content":[
                {"type":"text","text":combined_envelope("输入框样式错乱")},
                {"type":"local_image","path":image}]}}));
        assert!(lab.tick());
        assert!(!lab.tick());
        let original = lab.store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].body, expected);
            assert_eq!(messages[0].extra["chatgptUserItemId"], "combined-user");
            messages[0].clone()
        });
        lab.store.mutate_sessions(|d| {
            d.sessions[0].messages[0].body = combined_envelope(&expected);
        }).unwrap();
        assert!(repair_stored_user_messages(&lab.store).unwrap());
        assert!(!repair_stored_user_messages(&lab.store).unwrap());
        lab.store.read(|d| {
            let repaired = &d.sessions.sessions[0].messages[0];
            assert_eq!(repaired.body, original.body);
            assert_eq!(repaired.id, original.id);
            assert_eq!(repaired.ts, original.ts);
            assert_eq!(repaired.extra, original.extra);
        });
    }

    #[test]
    fn live_wrapped_image_prompt_adopts_phone_echo_and_imports_image_only_turns() {
        let mut lab = Lab::new();
        let path = lab.thread("wrapped");
        let image = lab.root.join("incoming.png");
        fs::write(&image, include_bytes!("../../../frontend/assets/linger-icon.png")).unwrap();
        lab.store.op_upsert_empty_session("chatgpt-wrapped").unwrap();
        let sent = format!("{}\n\n看图", local_image_body(image.to_str().unwrap()));
        lab.store.op_append_message("chatgpt-wrapped", "user".into(), sent.clone(), false).unwrap();
        for (turn, item, text) in [("t1", "u1", "看图\n"), ("t2", "u2", "")] {
            lab.write(&path, json!({"type":"task_started","turn_id":turn}));
            lab.write(&path, json!({"type":"item_completed","turn_id":turn,"completed_at_ms":lab.now,
                "item":{"type":"UserMessage","id":item,"content":[
                    {"type":"text","text":image_envelope(text)},
                    {"type":"local_image","path":image}]}}));
            assert!(lab.tick());
            assert!(!lab.tick());
        }
        lab.store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 2, "Wrapped phone echo must not duplicate the user's image turn");
            let phone = messages.iter().find(|m| m.extra["chatgptUserItemId"] == "u1").unwrap();
            assert!(phone.body == sent, "Adoption keeps the original phone message body");
            let image_only = messages.iter().find(|m| m.extra["chatgptUserItemId"] == "u2").unwrap();
            let (text, images) = crate::wait::split_embedded_images(&image_only.body);
            assert!(text.is_empty());
            assert_eq!(images.len(), 1);
        });
    }

    #[test]
    fn native_local_images_embed_pixels_including_image_only_turns() {
        let lab = Lab::new();
        let image = lab.root.join("native photo (1).png");
        fs::write(&image, include_bytes!("../../../frontend/assets/linger-icon.png")).unwrap();
        for kind in ["local_image", "localImage", "LocalImage"] {
            let body = message_body(&json!({"content":[{"type":kind,"path":image}]}), true);
            let (text, images) = crate::wait::split_embedded_images(&body);
            assert!(text.is_empty());
            assert_eq!(images.len(), 1);
            assert_eq!(images[0]["mimeType"], "image/png");
            assert!(!body.contains(&lab.root.to_string_lossy().to_string()));
        }
        let missing = image.with_extension("missing.png");
        assert_eq!(local_image_body(missing.to_str().unwrap()), format!("![图片]({})", missing.display()));
    }

    #[test]
    fn stored_native_image_repair_is_idempotent_and_keeps_message_identity() {
        let mut lab = Lab::new();
        let path = lab.thread("image-repair");
        let image = lab.root.join("old photo.png");
        fs::write(&image, include_bytes!("../../../frontend/assets/linger-icon.png")).unwrap();
        let old = format!("原文\n![图片]({})", image.display());
        lab.user(&path, "image-turn", "image-user", &old);
        assert!(lab.tick());
        let before = lab.store.read(|d| d.sessions.sessions[0].messages[0].id.clone());
        assert!(repair_stored_user_messages(&lab.store).unwrap());
        assert!(!repair_stored_user_messages(&lab.store).unwrap());
        lab.store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].id, before);
            assert!(messages[0].body.starts_with("原文\n"));
            assert!(messages[0].body.contains("](data:image/png;base64,"));
            assert_eq!(messages[0].extra["chatgptUserItemId"], "image-user");
        });
    }

    #[test]
    fn live_native_image_turn_is_imported_once_with_text_and_pixels() {
        let mut lab = Lab::new();
        let path = lab.thread("native-image");
        let image = lab.root.join("incoming.png");
        fs::write(&image, include_bytes!("../../../frontend/assets/linger-icon.png")).unwrap();
        lab.write(&path, json!({"type":"task_started","turn_id":"turn"}));
        lab.write(&path, json!({"type":"item_completed","turn_id":"turn","completed_at_ms":lab.now,
            "item":{"type":"UserMessage","id":"native-item","content":[
                {"type":"text","text":"图文测试"},{"type":"local_image","path":image}]}}));
        assert!(lab.tick());
        assert!(!lab.tick());
        lab.store.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1);
            assert!(messages[0].body.starts_with("图文测试\n"));
            assert!(messages[0].body.contains("](data:image/png;base64,"));
        });
    }

    struct Lab {
        root: PathBuf,
        store: Store,
        wait: WaitState,
        observer: Observer,
        now: i64,
    }

    impl Lab {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(1);
            let root = std::env::temp_dir().join(format!(
                "linger-chatgpt-ingress-{}-{}-{}",
                std::process::id(),
                crate::store::now_ms(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("sessions")).unwrap();
            let db = Connection::open(root.join("state_5.sqlite")).unwrap();
            db.execute_batch(
                "CREATE TABLE threads(id TEXT,cwd TEXT,rollout_path TEXT,updated_at INTEGER,
                archived INTEGER,source TEXT,originator TEXT);",
            )
            .unwrap();
            let now = crate::store::now_ms();
            Self {
                store: Store::load(root.join("store")),
                wait: WaitState::default(),
                observer: Observer {
                    started_at: now,
                    readers: HashMap::new(),
                },
                root,
                now,
            }
        }
        fn thread(&self, id: &str) -> PathBuf {
            let cwd = self.root.join(format!("project-{id}"));
            fs::create_dir_all(&cwd).unwrap();
            let path = self.root.join("sessions").join(format!("{id}.jsonl"));
            fs::write(&path, "").unwrap();
            Connection::open(self.root.join("state_5.sqlite"))
                .unwrap()
                .execute(
                    "INSERT INTO threads VALUES(?1,?2,?3,1,0,'vscode','Codex Desktop')",
                    rusqlite::params![id, cwd.to_string_lossy(), path.to_string_lossy()],
                )
                .unwrap();
            path
        }
        fn write(&self, path: &Path, payload: Value) {
            writeln!(
                fs::OpenOptions::new().append(true).open(path).unwrap(),
                "{}",
                json!({"type":"event_msg","payload":payload})
            )
            .unwrap();
        }
        fn user(&self, path: &Path, turn: &str, item: &str, text: &str) {
            self.write(path, json!({"type":"task_started","turn_id":turn}));
            self.write(
                path,
                json!({"type":"item_completed","turn_id":turn,"completed_at_ms":self.now,
                "item":{"type":"UserMessage","id":item,"content":[{"type":"text","text":text}]}}),
            );
        }
        fn tick(&mut self) -> bool {
            self.observer
                .tick(&self.root, &self.store, &self.wait)
                .unwrap()
        }
    }
    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn restart_does_not_treat_an_unfinished_rollout_as_live_activity() {
        let mut lab = Lab::new();
        let existing = lab.thread("restart-stale");
        lab.user(&existing, "old-turn", "old-user", "same prompt");
        assert!(lab.tick());
        assert!(lab.wait.is_replying("chatgpt-restart-stale"));

        // Interrupted desktop turns can end without any terminal log record.
        // A recently touched file and a missing task_complete are not liveness.
        let unseen = lab.thread("restart-unseen");
        lab.user(&unseen, "unseen-turn", "unseen-user", "old unseen prompt");
        lab.wait = WaitState::default();
        lab.observer.readers.clear();
        lab.observer.started_at = lab.now + 1;
        lab.tick();
        assert!(!lab.wait.is_replying("chatgpt-restart-stale"));
        assert!(!lab.wait.is_replying("chatgpt-restart-unseen"));
        assert_eq!(lab.store.read(|d| d.sessions.sessions.len()), 2);

        lab.write(&existing, json!({"type":"thread_settings_applied"}));
        assert!(!lab.tick());
        assert!(!lab.wait.is_replying("chatgpt-restart-stale"));

        // A real new user turn, including repeated text, still lights replying.
        lab.now += 2;
        lab.user(&existing, "new-turn", "new-user", "same prompt");
        assert!(lab.tick());
        assert!(lab.wait.is_replying("chatgpt-restart-stale"));
        assert!(!lab.wait.is_replying("chatgpt-restart-unseen"));
    }

    #[test]
    fn restart_recovers_an_old_turn_when_new_execution_arrives_without_cdp() {
        let mut lab = Lab::new();
        let path = lab.thread("restart-active");
        lab.user(&path, "old-turn", "old-user", "long running task");
        assert!(lab.tick());
        lab.wait = WaitState::default();
        lab.observer.readers.clear();
        lab.observer.started_at = lab.now + RECOVER_MS + 1;
        lab.tick();
        assert!(!lab.wait.is_replying("chatgpt-restart-active"));

        lab.write(&path, json!({"type":"item_completed","turn_id":"old-turn",
            "completed_at_ms":lab.observer.started_at + 10,
            "item":{"type":"Reasoning","id":"new-reasoning"}}));
        assert!(lab.tick(), "post-restart execution must recover an hours-old turn");
        assert_eq!(lab.wait.snapshot(None)["sessionRuntimeStatuses"]["chatgpt-restart-active"]["status"], "replying");
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
        assert!(!lab.tick(), "unchanged evidence must not be reapplied");
        lab.write(&path, json!({"type":"task_complete","turn_id":"old-turn"}));
        assert!(lab.tick());
        assert!(!lab.wait.is_replying("chatgpt-restart-active"));
    }

    #[test]
    fn restart_recovers_execution_already_written_before_the_first_poll() {
        for item in [json!({"type":"CommandExecution","id":"command"}),
            json!({"type":"AgentMessage","phase":"commentary","id":"message"}),
            json!({"type":"McpToolCall","server":"filesystem","tool":"read_file"})] {
            let mut lab = Lab::new();
            let path = lab.thread("restart-first-poll");
            lab.user(&path, "t", "u", "task started before Linger");
            lab.observer.started_at = lab.now + RECOVER_MS + 1;
            lab.write(&path, json!({"type":"item_completed","turn_id":"t",
                "completed_at_ms":lab.observer.started_at + 1,
                "item":item}));
            lab.tick();
            assert!(lab.wait.is_replying("chatgpt-restart-first-poll"));
            assert!(!lab.tick());
        }
    }

    #[test]
    fn restart_execution_does_not_override_waiting_or_an_explicit_stop() {
        for stopped in [false, true] {
            let mut lab = Lab::new();
            let path = lab.thread("restart-owned");
            lab.user(&path, "t", "u", "owned state");
            lab.tick();
            lab.wait = WaitState::default();
            lab.observer.readers.clear();
            lab.observer.started_at = lab.now + 1;
            if stopped {
                lab.wait.abort_session_waits("chatgpt-restart-owned");
            } else {
                enqueue_failure_wait(&lab, "chatgpt-restart-owned");
            }
            lab.write(&path, json!({"type":"item_completed","turn_id":"t",
                "completed_at_ms":lab.observer.started_at + 1,
                "item":{"type":"Reasoning","id":"r"}}));
            lab.tick();
            assert!(!lab.wait.is_replying("chatgpt-restart-owned"));
            if !stopped {
                assert!(lab.wait.has_pending_for_session("chatgpt-restart-owned"));
                lab.wait.clear_session("chatgpt-restart-owned", false);
                assert!(!lab.tick(), "consumed execution evidence cannot revive a cleared wait");
                assert!(!lab.wait.is_replying("chatgpt-restart-owned"));
            }
        }
    }

    #[test]
    fn restart_replay_noise_wait_renewals_and_terminal_turns_do_not_relight() {
        for kind in ["old-execution", "wrong-turn", "wait", "settings", "finished", "aborted", "partial"] {
            let mut lab = Lab::new();
            let path = lab.thread("restart-noise");
            lab.user(&path, "t", "u", "stale task");
            lab.tick();
            lab.wait = WaitState::default();
            lab.observer.readers.clear();
            lab.observer.started_at = lab.now + 1;
            let at = if kind == "old-execution" { lab.now } else { lab.now + 2 };
            let item = if kind == "wait" { json!({"type":"McpToolCall","server":"linger","tool":"wait_for_user_input"}) }
                else { json!({"type":"Reasoning","id":"r"}) };
            let event = json!({"type":if kind == "settings" { "thread_settings_applied" } else { "item_completed" },
                "turn_id":if kind == "wrong-turn" { "earlier-turn" } else { "t" },
                "completed_at_ms":at,"item":item});
            if kind == "partial" {
                write!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}",
                    json!({"type":"event_msg","payload":event})).unwrap();
            } else {
                lab.write(&path, event);
            }
            if matches!(kind, "finished" | "aborted") {
                lab.write(&path, json!({"type":if kind == "finished" { "task_complete" } else { "turn_aborted" },"turn_id":"t"}));
            }
            lab.tick();
            assert!(!lab.wait.is_replying("chatgpt-restart-noise"), "{kind} is not live execution");
            assert!(!lab.tick(), "{kind} replay must be idempotent");
        }
    }

    #[test]
    fn bound_history_repairs_a_missing_followup_without_reviving_the_turn() {
        let mut lab = Lab::new();
        let path = lab.thread("missing-followup");
        lab.user(&path, "first", "u1", "opening");
        assert!(lab.tick());
        let id = "chatgpt-missing-followup";
        lab.store.op_append_message(id, "assistant".into(), "previous answer".into(), false).unwrap();
        lab.now += 100;
        lab.user(&path, "second", "u2", "followup");
        lab.write(&path, json!({"type":"task_complete","turn_id":"second"}));
        // Restart after the followup finished: it is history, not new work.
        lab.observer.readers.clear();
        lab.observer.started_at = lab.now + 1;
        lab.wait = WaitState::default();
        assert!(lab.tick());
        lab.store.read(|d| {
            let s = d.sessions.sessions.iter().find(|s| s.id == id).unwrap();
            assert_eq!(s.messages.iter().filter(|m| m.role == "user").map(|m| m.body.as_str()).collect::<Vec<_>>(), ["opening", "followup"]);
            assert_eq!(s.messages.iter().find(|m| m.extra.get("chatgptUserItemId") == Some(&json!("u2"))).unwrap().ts, lab.now);
            assert_eq!(s.messages.iter().filter(|m| m.role == "assistant").count(), 1);
        });
        assert!(!lab.wait.is_replying(id));
        assert!(!lab.tick());
        lab.observer.readers.clear();
        assert!(!lab.tick());
    }

    #[test]
    fn one_poll_preserves_multiple_distinct_users_with_identical_text() {
        let mut lab = Lab::new();
        let path = lab.thread("batch");
        lab.user(&path, "t1", "u1", "same text");
        lab.now += 1;
        lab.user(&path, "t2", "u2", "same text");
        assert!(lab.tick());
        lab.store.read(|d| {
            let s = d.sessions.sessions.iter().find(|s| s.id == "chatgpt-batch").unwrap();
            assert_eq!(s.messages.len(), 2);
            assert_eq!(s.messages[0].extra["chatgptUserItemId"], "u1");
            assert_eq!(s.messages[1].extra["chatgptUserItemId"], "u2");
        });
        assert!(!lab.tick());
    }

    #[test]
    fn history_repair_preserves_explicit_message_deletion() {
        let mut lab = Lab::new();
        let path = lab.thread("deleted-user");
        lab.user(&path, "t1", "u1", "intentionally removed");
        assert!(lab.tick());
        assert!(lab.store.op_delete_message("chatgpt-deleted-user", "codex-user-u1").unwrap());
        lab.observer.readers.clear();
        lab.tick();
        lab.store.read(|d| assert!(d.sessions.sessions[0].messages.is_empty()));
        // Subsequent assistant activity also must not put the deleted user back.
        lab.write(&path, json!({"type":"task_complete","turn_id":"t1"}));
        lab.tick();
        lab.store.read(|d| assert!(d.sessions.sessions[0].messages.is_empty()));
    }

    #[test]
    fn chatgpt_ingress_imports_user_and_project_before_any_answer_or_wait() {
        let mut lab = Lab::new();
        let path = lab.thread("a");
        lab.user(&path, "turn-a", "user-a", "客户端刚发出的消息");
        assert!(lab.tick());
        assert!(lab.wait.is_replying("chatgpt-a"));
        assert!(!lab.wait.has_pending_for_session("chatgpt-a"));
        lab.store.read(|d| {
            let s = &d.sessions.sessions[0];
            assert_eq!(s.id, "chatgpt-a");
            assert_eq!(s.messages.len(), 1);
            assert_eq!(s.messages[0].role, "user");
            assert_eq!(s.messages[0].body, "客户端刚发出的消息");
            assert_eq!(s.extra["chatgptThreadId"], "a");
            assert!(s.workspace_is_authoritative());
            assert_eq!(
                s.workspace.as_deref(),
                Some(
                    crate::commands::workspace::normalize_path(&lab.root.join("project-a"))
                        .as_str()
                )
            );
        });
        assert!(!lab.tick());
        lab.write(&path, json!({"type":"item_completed","turn_id":"turn-a","item":{
            "type":"AgentMessage","phase":"final_answer","content":[{"type":"Text","text":"完成"}]}}));
        lab.write(&path, json!({"type":"task_complete","turn_id":"turn-a"}));
        assert!(lab.tick());
        assert!(!lab.wait.is_replying("chatgpt-a"));
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 2);
    }

    #[test]
    fn completed_desktop_turn_retires_a_stale_watch_at_the_send_boundary() {
        let mut lab = Lab::new();
        let path = lab.thread("completed-preflight");
        lab.user(&path, "finished-turn", "finished-user", "opening");
        assert!(lab.tick());
        let id = "chatgpt-completed-preflight";
        super::super::chatgpt_desktop::test_set_generating(id, true);
        let ended_at = crate::store::now_ms() + 100;
        writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}",
            json!({"timestamp":crate::mirror::model::ms_to_iso_utc(ended_at),
                "type":"event_msg","payload":{"type":"task_complete","turn_id":"finished-turn"}})).unwrap();
        assert!(reconcile_terminal_rollout(&lab.store, &lab.wait, id, &path).unwrap());
        assert!(!lab.wait.is_replying(id));
        assert!(!super::super::chatgpt_desktop::is_generating(id));
        assert!(!lab.wait.grok_send_should_queue(id));
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, id, &path).unwrap());

        // A locally accepted next message can precede its native log flush.
        lab.store.op_append_message(id, "user".into(), "newer accepted input".into(), true).unwrap();
        lab.store.mutate_sessions(|data| {
            data.sessions.iter_mut().find(|s| s.id == id).unwrap().messages.last_mut().unwrap().ts = ended_at + 1;
        }).unwrap();
        lab.wait.start_replying_from_user(id, id);
        super::super::chatgpt_desktop::test_set_generating(id, true);
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, id, &path).unwrap());
        assert!(lab.wait.is_replying(id));
        assert!(super::super::chatgpt_desktop::is_generating(id));
        super::super::chatgpt_desktop::test_set_generating(id, false);
    }

    #[test]
    fn desktop_turn_aborted_immediately_clears_reply_wait_and_native_watch() {
        for event in ["turn_aborted", "task_aborted"] {
            for waiting in [false, true] {
                let mut lab = Lab::new();
                let path = lab.thread("abort");
                lab.user(&path, "turn-a", "user-a", "interrupt this turn");
                assert!(lab.tick());
                lab.wait.start_replying_from_user("chatgpt-other", "chatgpt-other");
                super::super::chatgpt_desktop::test_set_generating("chatgpt-abort", true);
                if waiting {
                    lab.wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
                        "sessionId":"chatgpt-abort","requestId":"wait-abort",
                        "mcpClient":"chatgpt","message":"waiting"}})), None, None);
                    assert!(lab.wait.has_pending_for_session("chatgpt-abort"));
                }
                lab.write(&path, json!({"type":event,"turn_id":"turn-a","reason":"interrupted"}));
                assert!(lab.tick(), "The first poll must push the offline state");
                assert!(!lab.wait.is_replying("chatgpt-abort"));
                assert!(!lab.wait.has_pending_for_session("chatgpt-abort"));
                assert!(!lab.wait.grok_send_should_queue("chatgpt-abort"));
                assert!(lab.wait.snapshot(Some("chatgpt-abort"))["sessionRuntimeStatuses"]["chatgpt-abort"].is_null());
                assert!(!super::super::chatgpt_desktop::is_generating("chatgpt-abort"));
                assert!(lab.wait.is_replying("chatgpt-other"));
                assert!(!lab.tick(), "Repeated polling must not relight the old turn");

                // A delayed abort of A cannot stop B, including an identical prompt.
                lab.user(&path, "turn-b", "user-b", "interrupt this turn");
                lab.write(&path, json!({"type":event,"turn_id":"turn-a"}));
                assert!(lab.tick());
                assert!(lab.wait.is_replying("chatgpt-abort"));
                super::super::chatgpt_desktop::test_set_generating("chatgpt-abort", false);
            }
        }
    }

    #[test]
    fn desktop_completion_preserves_live_wait_but_restart_reconciles_abort() {
        let mut lab = Lab::new();
        let path = lab.thread("ended");
        lab.user(&path, "t", "u", "question");
        lab.tick();
        lab.wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":"chatgpt-ended","requestId":"wait-ended",
            "mcpClient":"chatgpt","message":"answer"}})), None, None);
        lab.write(&path, json!({"type":"task_complete","turn_id":"t"}));
        lab.tick();
        assert!(lab.wait.has_pending_for_session("chatgpt-ended"));
        lab.write(&path, json!({"type":"turn_aborted","turn_id":"t"}));
        lab.observer.readers.clear();
        lab.observer.started_at = lab.now + 1;
        assert!(lab.tick());
        assert!(!lab.wait.has_pending_for_session("chatgpt-ended"));
        assert!(!lab.wait.is_replying("chatgpt-ended"));
        assert!(!lab.tick());
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
    }

    fn overload(lab: &Lab, path: &Path, turn: &str) {
        lab.write(path, json!({"type":"task_complete","turn_id":turn,"error":{
            "message":"Selected model is at capacity. Please try a different model.",
            "codex_error_info":"server_overloaded"}}));
    }

    fn enqueue_failure_wait(lab: &Lab, id: &str) {
        lab.wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":id,"requestId":format!("wait-{id}"),
            "mcpClient":"chatgpt","message":"answer"}})), None, None);
    }

    #[test]
    fn errored_completion_clears_ghost_wait_and_explains_failure_once() {
        let mut lab = Lab::new();
        let path = lab.thread("overload");
        lab.user(&path, "failed-turn", "user-a", "question");
        lab.tick();
        enqueue_failure_wait(&lab, "chatgpt-overload");
        lab.wait.start_replying_from_user("chatgpt-other", "chatgpt-other");
        overload(&lab, &path, "failed-turn");
        assert!(lab.tick());
        assert!(!lab.wait.has_pending_for_session("chatgpt-overload"));
        assert!(!lab.wait.grok_send_should_queue("chatgpt-overload"));
        assert!(lab.wait.is_replying("chatgpt-other"));
        assert!(!lab.tick());
        lab.store.read(|d| {
            let session = &d.sessions.sessions[0];
            assert_eq!(session.messages.len(), 2);
            assert!(session.messages[1].body.contains("容量已满"));
            assert_eq!(session.messages[1].extra["chatgptTurnError"], "failed-turn");
        });
        enqueue_failure_wait(&lab, "chatgpt-overload");
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-overload", &path).unwrap());
        assert!(!lab.wait.has_pending_for_session("chatgpt-overload"));
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 2);
    }

    #[test]
    fn send_boundary_reconciles_failure_before_background_poll_and_keeps_next_turn() {
        let mut lab = Lab::new();
        let path = lab.thread("preflight");
        lab.user(&path, "failed-turn", "u1", "question");
        lab.tick();
        enqueue_failure_wait(&lab, "chatgpt-preflight");
        overload(&lab, &path, "failed-turn");
        assert!(reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-preflight", &path).unwrap());
        assert!(!lab.wait.has_pending_for_session("chatgpt-preflight"));
        assert!(!lab.wait.grok_send_should_queue("chatgpt-preflight"));
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-preflight", &path).unwrap());
        lab.tick();
        lab.user(&path, "next-turn", "u2", "question");
        overload(&lab, &path, "failed-turn");
        lab.tick();
        enqueue_failure_wait(&lab, "chatgpt-preflight");
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-preflight", &path).unwrap());
        assert!(lab.wait.has_pending_for_session("chatgpt-preflight"), "Old failure must not consume the new wait");
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 3);
    }

    #[test]
    fn restart_reconciles_failed_completion_without_importing_old_history() {
        let mut lab = Lab::new();
        let path = lab.thread("restart-error");
        lab.user(&path, "failed-turn", "u1", "question");
        lab.tick();
        enqueue_failure_wait(&lab, "chatgpt-restart-error");
        overload(&lab, &path, "failed-turn");
        lab.observer.readers.clear();
        lab.observer.started_at = lab.now + 1;
        assert!(lab.tick());
        assert!(!lab.wait.has_pending_for_session("chatgpt-restart-error"));
        assert!(!lab.tick());
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 2);
    }

    #[test]
    fn unavailable_or_partial_failure_log_is_not_a_reason_to_replay_input() {
        let mut lab = Lab::new();
        let path = lab.thread("partial-error");
        lab.user(&path, "turn-a", "u1", "question");
        lab.tick();
        enqueue_failure_wait(&lab, "chatgpt-partial-error");
        write!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{{\"type\":\"event_msg\"").unwrap();
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-partial-error", &path).unwrap());
        assert!(!reconcile_terminal_rollout(&lab.store, &lab.wait, "chatgpt-partial-error", &path.with_extension("missing")).unwrap());
        assert!(lab.wait.has_pending_for_session("chatgpt-partial-error"));
    }

    #[test]
    fn delayed_terminal_error_cannot_clear_an_accepted_new_native_send() {
        let mut lab = Lab::new();
        let path = lab.thread("new-send");
        lab.user(&path, "old-turn", "u1", "old question");
        lab.tick();
        let mut reader = Reader::default();
        reader.refresh(&path).unwrap();
        reader.turn.failure = Some(json!({"codex_error_info":"server_overloaded"}));
        reader.turn.ended_at = lab.now;
        lab.store.mutate_sessions(|data| {
            data.sessions[0].messages.push(Message { id:"new-send".into(), role:"user".into(),
                ts:lab.now + 1, body:"new question".into(), extra:Default::default() });
        }).unwrap();
        lab.wait.start_replying_from_user("chatgpt-new-send", "chatgpt-new-send");
        assert!(!settle_failure(&lab.store, &lab.wait, "chatgpt-new-send", &reader.turn).unwrap());
        assert!(lab.wait.is_replying("chatgpt-new-send"));
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 2);
    }

    #[test]
    fn chatgpt_first_send_image_bytes_adopt_empty_key_before_publishing_a_discovery_row() {
        let mut lab = Lab::new();
        let path = lab.thread("image-empty-key");
        let cwd = lab.root.join("project-image-empty-key");
        let created = super::super::chatgpt_desktop::create_session(&lab.store, &cwd.to_string_lossy()).unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        let original = "![phone.jpeg](data:image/jpeg;base64,aW1hZ2U=)\n\nExplain";
        lab.store.op_append_message_with(&id, "user".into(), original.into(), false, |session| {
            session.extra.insert("pageThreadId".into(), json!(""));
            session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":lab.now}));
        }).unwrap();
        lab.wait.start_replying_from_user(&id, &id);
        lab.user(&path, "image-turn", "native-image-user", "Explain\n![clipboard.jpeg](data:image/jpeg;base64,aW1hZ2U=)");
        assert!(lab.tick(), "Exact image content must identify the original draft without waiting for a sidebar key");
        lab.store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, id);
            assert_eq!(row.extra["chatgptThreadId"], "image-empty-key");
            assert_eq!(row.extra["draft"], false);
            assert_eq!(row.messages.len(), 1);
            assert_eq!(row.messages[0].body, original);
            assert_eq!(row.messages[0].extra["chatgptUserItemId"], "native-image-user");
        });
        assert!(lab.wait.is_replying(&id));
        assert!(!lab.wait.is_replying("chatgpt-image-empty-key"));
        assert!(!lab.tick(), "Repeated polls cannot create a second row or duplicate the image");
    }

    #[test]
    fn chatgpt_first_send_image_defers_discovery_after_local_key_acceptance() {
        for prefix in ["client-new-thread:", "local:client-new-thread:"] {
            let mut lab = Lab::new();
            let path = lab.thread("image-first");
            let cwd = lab.root.join("project-image-first");
            let created = super::super::chatgpt_desktop::create_session(&lab.store, &cwd.to_string_lossy()).unwrap();
            let id = created["sessionId"].as_str().unwrap().to_owned();
            let body = "![phone.png](data:image/png;base64,AAAA)\n\nExplain this image";
            lab.store.op_append_message_with(&id, "user".into(), body.into(), false, |session| {
                session.extra.insert("draft".into(), json!(false));
                session.extra.insert("pageThreadId".into(), json!(format!("{prefix}temporary-image-key")));
                session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain this image","at":lab.now}));
            }).unwrap();
            lab.wait.start_replying_from_user(&id, &id);
            lab.user(&path, "image-turn", "native-image-user", "Explain this image\n![图片](data:image/png;base64,BBBB)");
            // Submit has returned and released its window claim. Native image
            // conversion means its full payload cannot identify the phone draft.
            assert!(!lab.tick(), "{prefix}: wait for the exact local-key binding");
            lab.store.read(|data| {
                assert_eq!(data.sessions.sessions.len(), 1, "No transient duplicate may be published");
                assert_eq!(data.sessions.sessions[0].id, id);
                assert_eq!(data.sessions.sessions[0].messages[0].body, body);
            });
            assert!(!lab.wait.is_replying("chatgpt-image-first"));
            // Sidebar identity arrives without any new rollout bytes.
            lab.store.mutate_sessions(|data| {
                let session = &mut data.sessions[0];
                session.extra.insert("pageThreadId".into(), json!("image-first"));
                session.extra.insert("chatgptThreadId".into(), json!("image-first"));
            }).unwrap();
            assert!(lab.tick());
            lab.store.read(|data| {
                assert_eq!(data.sessions.sessions.len(), 1);
                let session = &data.sessions.sessions[0];
                assert_eq!(session.id, id);
                assert_eq!(session.messages.len(), 1, "Native echo must tag the original image bubble");
                assert_eq!(session.messages[0].body, body);
                assert_eq!(session.messages[0].extra["chatgptUserItemId"], "native-image-user");
            });
            assert!(!lab.tick());
        }
    }

    #[test]
    fn chatgpt_first_send_deferred_image_keeps_a_fast_completed_answer() {
        let mut lab = Lab::new();
        let path = lab.thread("fast-image");
        let cwd = lab.root.join("project-fast-image");
        let created = super::super::chatgpt_desktop::create_session(&lab.store, &cwd.to_string_lossy()).unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        lab.store.op_append_message_with(&id, "user".into(), "![phone](data:image/png;base64,AAAA)\n\nExplain".into(), false, |session| {
            session.extra.insert("draft".into(), json!(false));
            session.extra.insert("pageThreadId".into(), json!("client-new-thread:fast-image-key"));
            session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":lab.now}));
        }).unwrap();
        lab.user(&path, "fast-turn", "fast-user", "Explain\n![图片](data:image/png;base64,BBBB)");
        lab.write(&path, json!({"type":"item_completed","turn_id":"fast-turn","completed_at_ms":lab.now + 1,
            "item":{"type":"AgentMessage","id":"fast-answer","phase":"final_answer",
                "content":[{"type":"Text","text":"Completed before identity arrived"}]}}));
        lab.write(&path, json!({"type":"task_complete","turn_id":"fast-turn"}));
        assert!(!lab.tick());
        assert!(!lab.tick(), "Deferred completed events remain available across repeated polls");
        lab.store.mutate_sessions(|data| {
            data.sessions[0].extra.insert("pageThreadId".into(), json!("fast-image"));
            data.sessions[0].extra.insert("chatgptThreadId".into(), json!("fast-image"));
        }).unwrap();
        assert!(lab.tick());
        lab.store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let session = &data.sessions.sessions[0];
            assert_eq!(session.id, id);
            assert_eq!(session.messages.len(), 2);
            assert_eq!(session.messages[0].extra["chatgptUserItemId"], "fast-user");
            assert_eq!(session.messages[1].body, "Completed before identity arrived");
            assert_eq!(session.messages[1].extra["chatgptAssistantItemId"], "fast-answer");
        });
        assert!(!lab.tick());
    }

    #[test]
    fn chatgpt_first_send_retries_unchanged_rollout_and_adopts_original_draft() {
        let mut lab = Lab::new();
        let path = lab.thread("first");
        let cwd = lab.root.join("project-first");
        let created = super::super::chatgpt_desktop::create_session(&lab.store, &cwd.to_string_lossy()).unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        lab.user(&path, "turn-first", "user-first", "first payload");
        super::super::chatgpt_desktop::test_with_window_claim(&id, || {
            lab.store.read(|data| assert!(super::super::chatgpt_desktop::first_send_in_progress(&data.sessions, &cwd.to_string_lossy()), "draft workspace {:?}, incoming {:?}",data.sessions.sessions[0].workspace,cwd));
            assert!(!lab.tick());
            assert_eq!(lab.store.read(|data| data.sessions.sessions.len()), 1);
            lab.store.op_append_message(&id, "user".into(), "first payload".into(), false).unwrap();
            lab.store.mutate_sessions(|data| {
                data.sessions[0].extra.insert("chatgptFirstSend".into(), json!({"body":"first payload","at":lab.now}));
            }).unwrap();
        });
        // No more bytes were appended. The deferred event must still run.
        assert!(lab.tick());
        lab.store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, id);
            assert_eq!(row.extra["chatgptThreadId"], "first");
            assert_eq!(row.messages.len(), 1);
            assert_eq!(row.messages[0].extra["chatgptUserItemId"], "user-first");
        });
        assert!(!lab.tick());
    }

    #[test]
    fn chatgpt_ingress_reuses_exact_mcp_binding_and_does_not_steal_selection() {
        let mut lab = Lab::new();
        let a = lab.thread("a");
        let b = lab.thread("b");
        lab.store.op_upsert_empty_session("mcp-123-1").unwrap();
        lab.store
            .mutate_sessions(|d| {
                let s = &mut d.sessions[0];
                s.extra.insert("platform".into(), json!("chatgpt"));
                s.extra.insert("chatgptThreadId".into(), json!("a"));
            })
            .unwrap();
        lab.user(&a, "ta", "ua", "相同标题");
        lab.user(&b, "tb", "ub", "相同标题");
        assert!(lab.tick());
        lab.store.read(|d| {
            assert_eq!(d.sessions.sessions.len(), 2);
            assert!(d
                .sessions
                .sessions
                .iter()
                .any(|s| s.id == "mcp-123-1" && s.messages.len() == 1));
            assert!(d.sessions.sessions.iter().any(|s| s.id == "chatgpt-b"));
            assert_eq!(d.sessions.active_session_id.as_deref(), Some("mcp-123-1"));
        });
    }

    #[test]
    fn chatgpt_ingress_deduplicates_restart_and_phone_echo_but_keeps_repeated_turns() {
        let mut lab = Lab::new();
        let path = lab.thread("a");
        lab.store.op_upsert_empty_session("chatgpt-a").unwrap();
        lab.store
            .op_append_message("chatgpt-a", "user".into(), "继续".into(), true)
            .unwrap();
        lab.user(&path, "t1", "u1", "继续");
        lab.tick();
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
        lab.observer.readers.clear();
        lab.tick();
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
        lab.user(&path, "t2", "u2", "继续");
        lab.tick();
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 2);
    }

    #[test]
    fn chatgpt_ingress_preserves_partial_records_and_ignores_response_context() {
        let mut lab = Lab::new();
        let path = lab.thread("a");
        let line = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t",
            "completed_at_ms":lab.now,"item":{"type":"UserMessage","id":"u",
            "content":[{"type":"text","text":"半行记录"}]}}})
        .to_string();
        fs::write(&path, &line[..line.len() / 2]).unwrap();
        assert!(!lab.tick());
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", &line[line.len() / 2..]).unwrap();
        drop(file);
        assert!(lab.tick());
        writeln!(
            fs::OpenOptions::new().append(true).open(&path).unwrap(),
            "{}",
            json!({"type":"response_item","payload":{"type":"message","role":"user",
                "content":[{"type":"input_text","text":"AGENTS.md / 环境上下文"}]}})
        )
        .unwrap();
        assert!(!lab.tick());
        assert_eq!(lab.store.read(|d| d.sessions.sessions[0].messages.len()), 1);
    }

    #[test]
    fn chatgpt_ingress_does_not_revive_deleted_or_old_finished_chats() {
        let mut lab = Lab::new();
        let a = lab.thread("a");
        let b = lab.thread("b");
        lab.user(&a, "ta", "ua", "旧消息");
        lab.write(&a, json!({"type":"task_complete","turn_id":"ta"}));
        lab.observer.started_at = lab.now + 1;
        lab.user(&b, "tb", "ub", "被删除的会话");
        lab.store.op_upsert_empty_session("chatgpt-b").unwrap();
        lab.store.op_delete_session("chatgpt-b").unwrap();
        assert!(!lab.tick());
        assert!(lab.store.read(|d| d.sessions.sessions.is_empty()));
    }

    #[test]
    fn desktop_takeover_retires_only_the_previous_user_wait_before_marking_replying() {
        // Desktop can steer the same still-open turn or start a different one.
        for next_turn in ["first-turn", "next-turn"] {
            let mut lab = Lab::new();
            let path = lab.thread("takeover");
            let id = "chatgpt-takeover";
            lab.user(&path, "first-turn", "first-user", "first question");
            assert!(lab.tick());
            writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}",
                json!({"type":"response_item","payload":{"type":"function_call",
                    "name":"mcp__linger__wait_for_user_input",
                    "arguments":json!({"message":"previous answer"}).to_string()}})).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let request = |session: &str, request: &str, message: &str| {
                crate::wait::WaitRequest::from_frame(&json!({"payload":{
                    "sessionId":session,"requestId":request,"mcpClient":"chatgpt","message":message}}))
            };
            lab.wait.enqueue(request(id, "old-wait", "previous answer"), None, Some(tx));
            lab.wait.enqueue(request("chatgpt-other", "other-wait", "other answer"), None, None);
            assert_eq!(lab.wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["status"], "waitingUser");

            lab.now += 1;
            lab.user(&path, next_turn, "next-user", "question sent directly from desktop");
            assert!(lab.tick());
            assert!(lab.wait.is_replying(id), "A new desktop question must enter replying immediately");
            assert!(!lab.wait.has_pending_for_session(id), "The old wait cannot mask the new question");
            assert_eq!(lab.wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["status"], "replying");
            assert_eq!(lab.wait.pending_request_ids("chatgpt-other"), vec!["other-wait"]);
            assert!(matches!(rx.try_recv().unwrap(), crate::wait::BridgeReply::Cancel { silent: true, .. }));
            assert!(!lab.wait.blocks_new_wait(id), "Retiring an old wait must not stop the new turn");
            assert!(!lab.tick(), "Reading the same question again is idempotent");

            lab.wait.enqueue(request(id, "new-wait", "new answer"), None, None);
            assert!(!lab.tick());
            assert_eq!(lab.wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["status"], "waitingUser");
        }
    }

    #[test]
    fn desktop_takeover_keeps_a_fresh_same_text_wait_and_a_fast_completed_answer() {
        for finished in [false, true] {
            let mut lab = Lab::new();
            let path = lab.thread("fast-takeover");
            let id = "chatgpt-fast-takeover";
            let call = || json!({"type":"response_item","payload":{"type":"custom_tool_call",
                "name":"exec","input":"await tools.mcp__linger__wait_for_user_input({message:'same answer'});"}});
            lab.user(&path, "first-turn", "first-user", "first question");
            assert!(lab.tick());
            writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}", call()).unwrap();
            lab.wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
                "sessionId":id,"requestId":"old","mcpClient":"chatgpt","message":"same answer"}})), None, None);
            lab.now += 1;
            lab.user(&path, "new-turn", "new-user", "second question");
            if finished {
                lab.write(&path, json!({"type":"item_completed","turn_id":"new-turn","completed_at_ms":lab.now+1,
                    "item":{"type":"AgentMessage","id":"final","phase":"final_answer",
                        "content":[{"type":"Text","text":"completed desktop answer"}]}}));
                lab.write(&path, json!({"type":"task_complete","turn_id":"new-turn"}));
            } else {
                writeln!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "{}", call()).unwrap();
                lab.wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
                    "sessionId":id,"requestId":"fresh","mcpClient":"chatgpt","message":"same answer"}})), None, None);
            }
            assert!(lab.tick());
            assert!(!lab.wait.is_replying(id), "A finished answer or current wait must stay settled");
            if finished {
                assert!(!lab.wait.has_pending_for_session(id), "An old wait must not survive a fast new answer");
                assert!(!lab.wait.model_wait_pending(id));
                assert!(lab.store.read(|data| data.sessions.sessions[0].messages.iter()
                    .any(|message| message.role == "assistant" && message.body == "completed desktop answer")));
            } else {
                assert_eq!(lab.wait.pending_request_ids(id), vec!["fresh"]);
                assert_eq!(lab.wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["status"], "waitingUser");
            }
        }
    }

    #[test]
    fn chatgpt_ingress_does_not_override_an_already_enqueued_wait() {
        let mut lab = Lab::new();
        let path = lab.thread("a");
        lab.user(&path, "t", "u", "很快完成的提问");
        let req = crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":"chatgpt-a","requestId":"wait-1","mcpClient":"chatgpt","message":"已经回复"}}));
        lab.wait.enqueue(req, None, None);
        lab.tick();
        assert!(lab.wait.has_pending_for_session("chatgpt-a"));
        assert!(!lab.wait.is_replying("chatgpt-a"));
    }

    #[test]
    fn chatgpt_ingress_excludes_subagents_cli_archives_and_paths_outside_sessions() {
        let mut lab = Lab::new();
        for id in ["agent", "cli", "archive", "escape"] {
            let path = lab.thread(id);
            lab.user(&path, id, id, "不应导入");
        }
        let db = Connection::open(lab.root.join("state_5.sqlite")).unwrap();
        db.execute("UPDATE threads SET source='subagent' WHERE id='agent'", [])
            .unwrap();
        db.execute(
            "UPDATE threads SET originator='codex_cli_rs' WHERE id='cli'",
            [],
        )
        .unwrap();
        db.execute("UPDATE threads SET archived=1 WHERE id='archive'", [])
            .unwrap();
        let outside = lab.root.join("outside.jsonl");
        fs::copy(lab.root.join("sessions/escape.jsonl"), &outside).unwrap();
        db.execute(
            "UPDATE threads SET rollout_path=?1 WHERE id='escape'",
            [outside.to_string_lossy()],
        )
        .unwrap();
        assert!(!lab.tick());
        assert!(lab.store.read(|d| d.sessions.sessions.is_empty()));
    }

    #[test]
    fn chatgpt_ingress_excludes_recon_workspaces_without_filtering_fixture_projects() {
        let mut lab = Lab::new();
        let db = Connection::open(lab.root.join("state_5.sqlite")).unwrap();
        let workspaces = [
            ("recon", lab.root.join(".linger-recon/run/fixture"), false),
            ("recon-case", lab.root.join(".LINGER-RECON/run/fixture"), false),
            ("recon-missing", lab.root.join(".linger-recon/deleted/fixture"), false),
            ("fixture", lab.root.join("workspace/fixture"), true),
            ("similar-name", lab.root.join(".linger-recon-copy/fixture"), true),
        ];
        for (id, cwd, _) in &workspaces {
            if *id != "recon-missing" {
                fs::create_dir_all(cwd).unwrap();
            }
            let path = lab.thread(id);
            db.execute("UPDATE threads SET cwd=?1 WHERE id=?2",
                rusqlite::params![cwd.to_string_lossy(), id]).unwrap();
            // Titles do not distinguish test traffic from legitimate user work.
            lab.user(&path, id, id, "Use the available functions.exec code tool");
        }
        assert!(lab.tick());
        lab.store.read(|data| {
            let sessions = &data.sessions.sessions;
            assert_eq!(sessions.len(), 2);
            for (id, _, expected) in &workspaces {
                assert_eq!(sessions.iter().any(|s| s.id == format!("chatgpt-{id}")), *expected, "{id}");
                assert_eq!(lab.wait.is_replying(&format!("chatgpt-{id}")), *expected, "{id}");
            }
        });
        assert!(!lab.tick());
    }
}
