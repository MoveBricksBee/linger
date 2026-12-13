//! Recover per-conversation identity and project ownership for ChatGPT MCP waits. The shared
//! MCP process cwd is deliberately ignored. Only a structured Linger delivery
//! recorded in a local Codex rollout links a minted session to a thread's cwd.
//! In-flight calls are resolved before publishing the first waiting frame.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tauri::Manager;

use crate::store::{Store, WORKSPACE_SOURCE_AUTHORITATIVE};

const THREAD_LIMIT: usize = 128;

// Thread identity is proven by the rollout even when cwd is a home directory
// or host output. Such directories must never become a project claim.
pub(crate) type ThreadOwner = (String, Option<String>);

#[derive(Default)]
struct Index {
    files: HashMap<PathBuf, CachedFile>,
}

struct CachedFile {
    len: u64,
    modified: Option<SystemTime>,
    cursor: u64,
    proof: RolloutEvidence,
    owner: ThreadOwner,
}

#[derive(Default)]
struct RolloutEvidence {
    ids: BTreeSet<String>,
    pending: HashMap<String, Vec<Value>>,
    pending_items: HashMap<String, Value>,
    exec_calls: HashSet<String>,
    yielded: HashMap<String, String>,
    wait_cells: HashMap<String, String>,
    saved: HashMap<String, Value>,
}

static INDEX: OnceLock<Mutex<Index>> = OnceLock::new();

fn index() -> &'static Mutex<Index> {
    INDEX.get_or_init(|| Mutex::new(Index::default()))
}

fn result_session(value: &Value) -> Option<String> {
    let content = value.get("content")?.as_array()?;
    let result = value.get("structuredContent")?;
    let id = result.get("sessionId")?.as_str()?;
    let request = result.get("requestId")?.as_str()?;
    result.get("text")?.as_str()?;
    if !(crate::cursor_identity::looks_minted(id) || super::is_chatgpt_id(id))
        || !request.starts_with("mcp-wait-")
    {
        return None;
    }
    // A typed MCP result, rather than arbitrary text mentioning another chat.
    if !content
        .iter()
        .any(|block| block["type"] == "text" && block["text"].is_string())
    {
        return None;
    }
    Some(id.to_owned())
}

fn is_linger_wait_item(item: &Value) -> bool {
    item["type"] == "McpToolCall" && item["server"] == "linger" && item["tool"] == "wait_for_user_input"
}

fn sessions_in_record(record: &Value) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let payload = &record["payload"];
    if record["type"] == "event_msg" && payload["type"] == "item_completed" {
        let item = &payload["item"];
        if is_linger_wait_item(item) {
            if let Some(id) = result_session(&item["result"]) {
                ids.insert(id);
            }
        }
        return ids;
    }
    if record["type"] != "response_item"
        || !matches!(
            payload["type"].as_str(),
            Some("function_call_output" | "custom_tool_call_output")
        )
    {
        return ids;
    }
    let mut accept = |text: &str| {
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            if let Some(id) = result_session(&value) {
                ids.insert(id);
            }
        }
    };
    match &payload["output"] {
        Value::String(text) => accept(text),
        Value::Array(blocks) => {
            for block in blocks {
                if matches!(block["type"].as_str(), Some("input_text" | "text")) {
                    if let Some(text) = block["text"].as_str() {
                        accept(text);
                    }
                }
            }
        }
        value => {
            if let Some(id) = result_session(value) {
                ids.insert(id);
            }
        }
    }
    ids
}

fn running_exec_cell(output: &Value) -> Option<String> {
    let text = output.as_str().or_else(|| {
        output.as_array()?.iter().find_map(|block| {
            matches!(block["type"].as_str(), Some("input_text" | "text"))
                .then(|| block["text"].as_str()).flatten()
        })
    })?;
    let cell = text.lines().next()?.strip_prefix("Script running with cell ID ")?.trim();
    (!cell.is_empty() && cell.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':')))
        .then(|| cell.to_owned())
}

impl RolloutEvidence {
    fn record(&mut self, record: &Value) {
        let Self { ids, pending, pending_items, exec_calls, yielded, wait_cells, saved } = self;
        ids.extend(sessions_in_record(record));
        let payload = &record["payload"];
        if record["type"] == "event_msg" {
            let item = &payload["item"];
            if let Some(id) = item["id"].as_str().filter(|id| !id.is_empty() && is_linger_wait_item(item)) {
                // Some hosts expose the evaluated MCP arguments while the call is
                // blocked, even when the enclosing JavaScript is dynamic.
                match payload["type"].as_str() {
                    Some("item_started") if item["arguments"].is_object() => {
                        pending_items.insert(id.to_owned(), item["arguments"].clone());
                    }
                    Some("item_completed") => { pending_items.remove(id); }
                    _ => {}
                }
            }
            if matches!(payload["type"].as_str(), Some("task_complete" | "task_aborted" | "turn_aborted")) {
                pending.clear();
                pending_items.clear();
                exec_calls.clear();
                yielded.clear();
                wait_cells.clear();
            }
            return;
        }
        if record["type"] != "response_item" {
            return;
        }
        let Some(call) = payload["call_id"].as_str() else {
            return;
        };
        match payload["type"].as_str() {
            Some("function_call_output" | "custom_tool_call_output") => {
                let running = running_exec_cell(&payload["output"]);
                if let Some(cell) = wait_cells.remove(call) {
                    if running.as_deref() != Some(cell.as_str()) {
                        if let Some(origin) = yielded.remove(&cell) {
                            pending.remove(&origin);
                            exec_calls.remove(&origin);
                        }
                    }
                } else if pending.contains_key(call) {
                    if let Some(cell) = running.filter(|_| exec_calls.contains(call)) {
                        // exec yielded while its MCP wait is still blocked.
                        // Its later wait call, rather than this wrapper
                        // result, determines when the pending evidence ends.
                        yielded.insert(cell, call.to_owned());
                    } else {
                        pending.remove(call);
                        exec_calls.remove(call);
                    }
                }
            }
            Some("function_call" | "custom_tool_call") => {
                let name = payload["name"].as_str().unwrap_or("");
                let args = payload["arguments"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                if matches!(name, "wait" | "functions.wait") {
                    if let Some(cell) = args.as_ref().and_then(|args| args["cell_id"].as_str()) {
                        if yielded.contains_key(cell) {
                            wait_cells.insert(call.to_owned(), cell.to_owned());
                        }
                    }
                }
                let calls = if matches!(
                    name,
                    "mcp__linger__wait_for_user_input" | "linger.wait_for_user_input"
                ) {
                    args.into_iter().filter(Value::is_object).collect()
                } else if matches!(name, "exec" | "functions.exec") {
                    let code = payload["input"]
                        .as_str()
                        .or_else(|| args.as_ref().and_then(|v| v["code"].as_str()))
                        .unwrap_or("");
                    // Exec can save the arguments before the wait is called
                    // in a later exec, so every exec contributes saved data.
                    super::chatgpt_wait_call::arguments(code, saved)
                } else {
                    Vec::new()
                };
                if !calls.is_empty() {
                    if matches!(name, "exec" | "functions.exec") {
                        exec_calls.insert(call.to_owned());
                    }
                    pending.insert(call.to_owned(), calls);
                }
            }
            _ => {}
        }
    }
}

impl CachedFile {
    fn refresh(&mut self, path: &Path, meta: &fs::Metadata) -> Result<(), String> {
        let modified = meta.modified().ok();
        if meta.len() < self.len || (meta.len() == self.len && modified != self.modified) {
            self.cursor = 0;
            self.proof = RolloutEvidence::default();
        }
        let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(self.cursor)).map_err(|e| e.to_string())?;
        // Read the history once, then only appended complete JSONL records.
        // A tail loses store()/load() arguments and long-lived yielded calls.
        let mut reader = BufReader::new(file.take(meta.len().saturating_sub(self.cursor)));
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line).map_err(|e| e.to_string())?;
            if read == 0 || !line.ends_with(b"\n") {
                break; // Retry an incomplete final record on the next refresh.
            }
            if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                self.proof.record(&record);
            }
            self.cursor += read as u64;
        }
        self.len = meta.len();
        self.modified = modified;
        Ok(())
    }
}

pub(super) fn state_database(root: &Path) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version = name
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse::<u32>()
                .ok()?;
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

impl Index {
    fn discover(
        &mut self,
        root: &Path,
    ) -> Result<HashMap<String, BTreeSet<ThreadOwner>>, String> {
        let Some(database) = state_database(root) else {
            return Ok(HashMap::new());
        };
        let db = Connection::open_with_flags(
            database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| e.to_string())?;
        db.busy_timeout(Duration::from_millis(200))
            .map_err(|e| e.to_string())?;
        let mut query = db
            .prepare("SELECT id, cwd, rollout_path FROM threads ORDER BY updated_at DESC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map([THREAD_LIMIT as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let allowed = [root.join("sessions"), root.join("archived_sessions")]
            .into_iter()
            .filter_map(|path| path.canonicalize().ok())
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        let mut evidence: HashMap<String, BTreeSet<ThreadOwner>> = HashMap::new();
        for row in rows {
            let (thread, cwd, rollout) = row.map_err(|e| e.to_string())?;
            let path = PathBuf::from(rollout);
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if !allowed.iter().any(|root| canonical.starts_with(root)) {
                continue;
            }
            let cwd = match crate::commands::workspace::claim_from_grok_cli_cwd(&cwd) {
                crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) => Some(cwd),
                _ => None,
            };
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            seen.insert(path.clone());
            let modified = meta.modified().ok();
            let file = self.files.entry(path.clone()).or_insert_with(|| CachedFile {
                len: 0, modified: None, cursor: 0, proof: RolloutEvidence::default(),
                owner: (thread.clone(), cwd.clone()),
            });
            if file.len != meta.len() || file.modified != modified {
                if file.refresh(&path, &meta).is_err() { continue; }
            }
            file.owner = (thread.clone(), cwd.clone());
            for id in &file.proof.ids {
                evidence
                    .entry(id.clone())
                    .or_default()
                    .insert((thread.clone(), cwd.clone()));
            }
        }
        self.files.retain(|path, _| seen.contains(path));
        Ok(evidence)
    }

    fn resolve_wait(
        &mut self,
        root: &Path,
        request: &crate::wait::WaitRequest,
    ) -> Option<ThreadOwner> {
        let evidence = self.discover(root).ok()?;
        self.owner_for(request, &evidence)
    }

    fn owner_for(
        &self,
        request: &crate::wait::WaitRequest,
        evidence: &HashMap<String, BTreeSet<ThreadOwner>>,
    ) -> Option<ThreadOwner> {
        let mut owners = evidence
            .get(&request.session_id)
            .cloned()
            .unwrap_or_default();
        if !request.message.is_empty() {
            for file in self.files.values() {
                if file.proof.pending_items.values().chain(file.proof.pending.values().flatten()).any(|args| {
                    args["message"].as_str() == Some(request.message.as_str())
                        && args["sessionId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map_or(true, |s| s == request.session_id)
                        && args["title"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map_or(true, |s| request.title.as_deref() == Some(s))
                }) {
                    owners.insert(file.owner.clone());
                }
            }
        }
        if owners.len() == 1 {
            owners.into_iter().next()
        } else {
            None
        }
    }
}

/// Resolve while the tool is still blocked; a completed result may not exist yet.
pub(crate) fn wait_owner(
    store: &Store,
    request: &crate::wait::WaitRequest,
) -> Option<ThreadOwner> {
    let known = store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == request.session_id
                || super::chatgpt_identity::has_alias(s, &request.session_id))?;
        if session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt") {
            return None;
        }
        Some((
            session.extra.get("chatgptThreadId")?.as_str().filter(|id| !id.is_empty())?.to_owned(),
            session.workspace_is_authoritative().then(|| session.workspace.clone()).flatten(),
        ))
    });
    if known.is_some() {
        return known;
    }
    let root = root_path()?;
    let deadline = Instant::now() + Duration::from_millis(750);
    let owner = loop {
        let owner = index().lock().ok()?.resolve_wait(&root, request);
        if let Some(owner) = owner { break owner; }
        if Instant::now() >= deadline { return None; }
        // The MCP frame can beat the rollout writer. Give exact evidence a
        // short first-frame grace period; later flushes are repaired below.
        std::thread::sleep(Duration::from_millis(50));
    };
    let conflict = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == request.session_id)
            .is_some_and(|session| {
                session
                    .extra
                    .get("chatgptThreadId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id != owner.0)
                    || (session.workspace_is_authoritative()
                        && session.workspace.as_deref().zip(owner.1.as_deref())
                            .is_some_and(|(known, cwd)| !crate::commands::same_workspace(known, cwd)))
            })
    });
    if conflict {
        return None;
    }
    eprintln!(
        "[chatgpt] first-frame identity session={} thread={} workspace={:?}",
        request.session_id, owner.0, owner.1
    );
    Some(owner)
}

fn reconcile(
    store: &Store,
    evidence: &HashMap<String, BTreeSet<ThreadOwner>>,
) -> Result<usize, String> {
    store.mutate_sessions_if_dirty(|data| {
        let mut count = 0;
        for session in &mut data.sessions {
            if session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt")
                || !(crate::cursor_identity::looks_minted(&session.id)
                    || super::is_chatgpt_id(&session.id))
            {
                continue;
            }
            let Some(matches) = evidence.get(&session.id) else { continue; };
            if matches.len() != 1 {
                continue;
            } // Conflicting rollout identities are never guessed.
            let (thread, cwd) = matches.iter().next().expect("one exact owner");
            let known_thread = session.extra.get("chatgptThreadId").and_then(Value::as_str);
            let page_thread = session.extra.get("pageThreadId").and_then(Value::as_str);
            if known_thread.filter(|id| !id.is_empty()).is_some_and(|known| known != thread)
                || page_thread.filter(|id| !id.is_empty()).is_some_and(|known|
                    known != thread && !super::chatgpt_identity::is_provisional_thread_id(known)) {
                continue;
            }
            let mut changed = false;
            if let Some(cwd) = cwd {
                if session.workspace_source.as_deref() == Some(WORKSPACE_SOURCE_AUTHORITATIVE)
                    && session.workspace.as_deref() != Some(cwd.as_str())
                    && known_thread.filter(|id| !id.is_empty()).is_none()
                {
                    continue;
                }
                if session.workspace.as_deref() != Some(cwd.as_str())
                    || session.workspace_source.as_deref() != Some(WORKSPACE_SOURCE_AUTHORITATIVE) {
                    session.workspace = Some(cwd.clone());
                    session.workspace_source = Some(WORKSPACE_SOURCE_AUTHORITATIVE.into());
                    changed = true;
                }
            }
            changed |= super::chatgpt_identity::bind_confirmed_thread(session, thread).unwrap_or(false);
            count += usize::from(changed);
        }
        (count, count > 0)
    })
}

fn reconcile_waits(
    store: &Store,
    wait: &crate::wait::WaitState,
    index: &Index,
    mut evidence: HashMap<String, BTreeSet<ThreadOwner>>,
) -> Result<usize, String> {
    let unbound = store.read(|data| data.sessions.sessions.iter().filter(|session|
        session.extra.get("platform").and_then(Value::as_str) == Some("chatgpt")
            && session.extra.get("chatgptThreadId").and_then(Value::as_str)
                .map_or(true, str::is_empty)
    ).map(|session| session.id.clone()).collect::<HashSet<_>>());
    for queued in wait.queued_waits().into_iter().filter(|queued| unbound.contains(&queued.session_id)) {
        let request = crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":queued.session_id,"requestId":queued.request_id,
            "message":queued.message,"title":queued.title,"mcpClient":"chatgpt"
        }}));
        if let Some(owner) = index.owner_for(&request, &evidence) {
            evidence.entry(request.session_id).or_default().insert(owner);
        }
    }
    let mut count = reconcile(store, &evidence)?;
    if count > 0 {
        // Rekey live channels and settle the original reply watcher in the
        // same recovery pass, before publishing desktop and phone state.
        count += super::chatgpt_identity::reconcile(store, wait)?;
    }
    Ok(count)
}

pub(super) fn root_path() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".codex"))
        })
}

/// Resolve only exact desktop thread keys. A draft's selected project is not
/// evidence of the cwd in which the desktop actually created that thread.
pub(super) fn thread_workspaces(threads: &BTreeSet<String>) -> HashMap<String, String> {
    if threads.is_empty() { return HashMap::new(); }
    root_path().and_then(|root| thread_workspaces_at(&root, threads)).unwrap_or_default()
}

fn thread_workspaces_at(root: &Path, threads: &BTreeSet<String>) -> Option<HashMap<String, String>> {
    let db = Connection::open_with_flags(state_database(root)?, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_millis(200)).ok()?;
    let mut query = db.prepare("SELECT cwd FROM threads WHERE id=?1").ok()?;
    let mut owners = HashMap::new();
    for thread in threads {
        let Ok(cwd) = query.query_row([thread], |row| row.get::<_, String>(0)) else { continue; };
        if let crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) =
            crate::commands::workspace::claim_from_grok_cli_cwd(&cwd)
        {
            owners.insert(thread.clone(), cwd);
        }
    }
    Some(owners)
}

pub(crate) fn rollout_path(store: &Store, session_id: &str) -> Option<PathBuf> {
    rollout_source(store, session_id).map(|(path, _)| path)
}

pub(crate) fn rollout_source(store: &Store, session_id: &str) -> Option<(PathBuf, bool)> {
    let (thread, binding, sdk_path, workspace) = store.read(|data| {
        let session = data.sessions.sessions.iter().find(|row| row.id == session_id)?;
        let thread = session.extra.get("chatgptThreadId")?.as_str()?.to_owned();
        let binding = session.extra.get(super::chatgpt_native::ACCOUNT_BINDING).cloned();
        let sdk_path = session.extra.get("chatgptNativeRolloutPath")
            .filter(|_| session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let workspace = session.workspace.as_deref()
            .filter(|_| session.workspace_is_authoritative())
            .map(PathBuf::from);
        Some((thread, binding, sdk_path, workspace))
    })?;

    // The native engine writes under the CODEX_HOME of the session's bound login.
    let root = match &binding {
        Some(binding) => Some(crate::client_accounts::chatgpt_profile_directory(store, binding).ok()?),
        None => root_path(),
    };
    let indexed = root.as_deref().and_then(|root| indexed_rollout(root, &thread));
    if let Some(path) = indexed.filter(|path| binding.is_none() || rollout_matches_thread(path, &thread)) {
        return Some((path, true));
    }

    // The engine may provide its rollout path before SQLite indexes the thread.
    let path = sdk_path?.canonicalize().ok()?;
    let allowed = if binding.is_some() {
        in_codex_rollout_directory(&path, root.as_deref()?)
    } else {
        path.starts_with(workspace?.canonicalize().ok()?)
    };
    (allowed && rollout_matches_thread(&path, &thread)).then_some((path, false))
}

fn indexed_rollout(root: &Path, thread: &str) -> Option<PathBuf> {
    let db = Connection::open_with_flags(state_database(root)?, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_millis(100)).ok()?;
    let path: String = db
        .query_row(
            "SELECT rollout_path FROM threads WHERE id=?1",
            [thread],
            |row| row.get(0),
        )
        .ok()?;
    let path = PathBuf::from(path).canonicalize().ok()?;
    in_codex_rollout_directory(&path, root).then_some(path)
}

fn in_codex_rollout_directory(path: &Path, root: &Path) -> bool {
    [root.join("sessions"), root.join("archived_sessions")]
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| path.starts_with(root))
}

fn rollout_matches_thread(path: &Path, thread: &str) -> bool {
    if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return false;
    }
    let Ok(file) = fs::File::open(path) else { return false; };
    let mut input = BufReader::new(file.take(64 * 1024));
    let mut first = String::new();
    input.read_line(&mut first).is_ok() && serde_json::from_str::<Value>(&first)
        .is_ok_and(|meta| meta["type"] == "session_meta" && meta["payload"]["id"] == thread)
}

pub fn spawn(app: tauri::AppHandle) {
    let Some(root) = root_path() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("chatgpt-workspaces".into())
        .spawn(move || loop {
            let changes = (|| {
                let mut index = index().lock().ok()?;
                let evidence = index.discover(&root).ok()?;
                reconcile_waits(&app.state::<Store>(), &app.state::<crate::wait::WaitState>(), &index, evidence).ok()
            })();
            if let Some(count) = changes {
                if count > 0 {
                    eprintln!(
                        "[chatgpt] restored project ownership for {count} MCP session(s)"
                    );
                    crate::bridge::request_state_push();
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_conflicting_alias_projects_use_exact_thread_database_cwd() {
        let root = std::env::temp_dir().join(format!("linger-thread-cwd-{}-{}", std::process::id(), crate::store::now_ms()));
        let actual = root.join("actual");
        fs::create_dir_all(&actual).unwrap();
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, cwd TEXT);").unwrap();
        for (thread, cwd) in [("exact-thread", actual.clone()), ("other-thread", root.join("missing"))] {
            db.execute("INSERT INTO threads VALUES (?1,?2)", rusqlite::params![thread, cwd.to_string_lossy()]).unwrap();
        }
        let threads = BTreeSet::from(["exact-thread".into(), "other-thread".into(), "no-such-thread".into()]);
        assert_eq!(thread_workspaces_at(&root, &threads), Some(HashMap::from([
            ("exact-thread".into(), crate::commands::workspace::normalize_path(&actual))
        ])));
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    fn result(id: &str) -> Value {
        json!({"content":[{"type":"text","text":"__TIMEOUT_RENEW__"}],
            "structuredContent":{"sessionId":id,"requestId":"mcp-wait-42","text":"__TIMEOUT_RENEW__"}})
    }

    fn yielded_wait_fixture(label: &str) -> (PathBuf, PathBuf, crate::wait::WaitRequest) {
        let root = std::env::temp_dir().join(format!(
            "linger-chatgpt-yield-{label}-{}-{}", std::process::id(), crate::store::now_ms()
        ));
        let logs = root.join("sessions");
        let cwd = root.join("project");
        fs::create_dir_all(&logs).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let rollout = logs.join("thread-a.jsonl");
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT, updated_at INTEGER);").unwrap();
        db.execute("INSERT INTO threads VALUES ('thread-a',?1,?2,1)",
            rusqlite::params![cwd.to_string_lossy(), rollout.to_string_lossy()]).unwrap();
        let args = json!({"sessionId":"mcp-123-1","message":"Completed review","title":"Review result"});
        let call = json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"exec-a","name":"exec",
            "input":format!("const args={args};store('delivery',args);for (;;) {{ const result=await tools.mcp__linger__wait_for_user_input(args); }}")}});
        fs::write(&rollout, format!("{call}\n")).unwrap();
        let request = crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "requestId":"mcp-wait-yield","sessionId":"mcp-123-1","mcpClient":"chatgpt",
            "message":"Completed review","title":"Review result"
        }}));
        (root, rollout, request)
    }

    fn append_rollout(path: &Path, record: Value) {
        use std::io::Write;
        writeln!(fs::OpenOptions::new().append(true).open(path).unwrap(), "{record}").unwrap();
    }

    fn wait_cell_call(call: &str, cell: &str, terminate: bool) -> Value {
        json!({"type":"response_item","payload":{"type":"function_call","call_id":call,
            "name":"functions.wait","arguments":json!({"cell_id":cell,"terminate":terminate}).to_string()}})
    }

    fn call_output(call: &str, output: Value) -> Value {
        json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":call,"output":output}})
    }

    #[test]
    fn stored_wait_helper_binds_before_first_renewal() {
        let (root, rollout, request) = yielded_wait_fixture("stored-helper");
        let code = r#"store("waitForReply",`async (args)=>{
            store("lingerArgs",args);
            const r=await tools.mcp__linger__wait_for_user_input(args);
            for(const part of r.content){if(part.type==="text")text(part.text)}
        }`);await eval(load("waitForReply"))({title:"Review result",message:`Completed review`,followups:["Check"]})"#;
        let record = json!({"type":"response_item","payload":{
            "type":"custom_tool_call","name":"exec","call_id":"first","input":code
        }});
        fs::write(&rollout, format!("{record}\n")).unwrap();
        let mut index = Index::default();
        let expected = Some(("thread-a".into(), Some(crate::commands::workspace::normalize_path(&root.join("project")))));
        assert_eq!(index.resolve_wait(&root, &request), expected);
        append_rollout(&rollout, call_output("first", json!("Script completed")));
        assert!(index.resolve_wait(&root, &request).is_none());
        append_rollout(&rollout, json!({"type":"response_item","payload":{
            "type":"custom_tool_call","name":"exec","call_id":"renew",
            "input":"await eval(load('waitForReply'))(load('lingerArgs'))"
        }}));
        assert_eq!(index.resolve_wait(&root, &request), expected);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chatgpt_wait_with_edited_link_binds_before_first_renewal() {
        let (root, rollout, mut request) = yielded_wait_fixture("edited-link");
        let raw = "Result [preview](/C:/one.png) [other](/C:/two.png)";
        let args = json!({"title":"Review result", "message":raw, "followups":["Open preview"]});
        let code = format!(r#"const args={args};args.message=args.message.replace("](/C:/","](C:/");store("delivery",args);const r=await tools.mcp__linger__wait_for_user_input(args);text(r);"#);
        let record = json!({"type":"response_item","payload":{
            "type":"custom_tool_call","name":"exec","call_id":"first","input":code
        }});
        fs::write(&rollout, format!("{record}\n")).unwrap();
        let mut index = Index::default();
        request.message = raw.into();
        assert!(index.resolve_wait(&root, &request).is_none(), "the original unsent text cannot claim a wait");
        request.message = "Result [preview](C:/one.png) [other](/C:/two.png)".into();
        let expected = Some(("thread-a".into(), Some(crate::commands::workspace::normalize_path(&root.join("project")))));
        assert_eq!(index.resolve_wait(&root, &request), expected, "first request, before any MCP result");
        append_rollout(&rollout, call_output("first", json!("Script running with cell ID g86:32\nOutput:\n")));
        assert_eq!(index.resolve_wait(&root, &request), expected);
        append_rollout(&rollout, wait_cell_call("poll", "g86:32", false));
        append_rollout(&rollout, call_output("poll", json!("Script completed\nOutput:\n")));
        assert!(index.resolve_wait(&root, &request).is_none());
        append_rollout(&rollout, json!({"type":"response_item","payload":{
            "type":"custom_tool_call","name":"exec","call_id":"next",
            "input":"await tools.mcp__linger__wait_for_user_input(load('delivery'));"
        }}));
        assert_eq!(index.resolve_wait(&root, &request), expected, "renewal uses the edited arguments");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_in_progress_wait_uses_evaluated_arguments_until_it_ends() {
        let (root, rollout, request) = yielded_wait_fixture("evaluated-arguments");
        fs::write(&rollout, "").unwrap();
        let event = |kind: &str, server: &str, id: &str| json!({
            "type":"event_msg", "payload":{"type":kind, "item":{
                "type":"McpToolCall", "server":server, "tool":"wait_for_user_input", "id":id,
                "arguments":{"message":request.message, "title":request.title}
            }}
        });
        let mut index = Index::default();
        append_rollout(&rollout, event("item_started", "other-server", "other"));
        assert!(index.resolve_wait(&root, &request).is_none());
        append_rollout(&rollout, event("item_started", "linger", "live"));
        append_rollout(&rollout, event("item_completed", "linger", "older"));
        assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a");
        append_rollout(&rollout, event("item_completed", "linger", "live"));
        assert!(index.resolve_wait(&root, &request).is_none());
        append_rollout(&rollout, event("item_started", "linger", "interrupted"));
        append_rollout(&rollout, json!({"type":"event_msg","payload":{"type":"turn_aborted"}}));
        assert!(index.resolve_wait(&root, &request).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yielded_exec_preserves_exact_wait_owner_until_matching_cell_finishes() {
        for (label, cell, output) in [
            ("string", "55", json!("Script running with cell ID 55\nWall time 1.0 seconds\nOutput:\n")),
            ("blocks", "g86:32", json!([{"type":"input_text","text":"Script running with cell ID g86:32\nWall time 1.0 seconds\nOutput:\n"}])),
        ] {
            let (root, rollout, request) = yielded_wait_fixture(label);
            let mut index = Index::default();
            assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a");
            append_rollout(&rollout, call_output("exec-a", output));
            assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a",
                "yielding exec has not completed the blocked MCP wait");

            append_rollout(&rollout, wait_cell_call("poll-a", cell, false));
            append_rollout(&rollout, call_output("poll-a", json!(format!("Script running with cell ID {cell}\nOutput:\n"))));
            assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a");
            append_rollout(&rollout, wait_cell_call("other-poll", "99", false));
            append_rollout(&rollout, call_output("other-poll", json!("Script completed\nOutput:\n")));
            assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a",
                "completion of another cell must not retire this wait");

            append_rollout(&rollout, wait_cell_call("last-poll", cell, false));
            append_rollout(&rollout, call_output("last-poll", json!("Script completed\nWall time 0.0 seconds\nOutput:\n")));
            assert!(index.resolve_wait(&root, &request).is_none(), "finished cell must retire pending evidence");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn yielded_exec_pending_wait_is_cleared_by_termination_and_turn_end() {
        for ending in ["terminated", "task_complete", "task_aborted", "turn_aborted"] {
            let (root, rollout, request) = yielded_wait_fixture(ending);
            append_rollout(&rollout, call_output("exec-a", json!("Script running with cell ID 55\nOutput:\n")));
            let mut index = Index::default();
            assert!(index.resolve_wait(&root, &request).is_some());
            if ending == "terminated" {
                append_rollout(&rollout, wait_cell_call("stop-poll", "55", true));
                append_rollout(&rollout, call_output("stop-poll", json!("Script terminated\nOutput:\n")));
            } else {
                append_rollout(&rollout, json!({"type":"event_msg","payload":{"type":ending}}));
            }
            assert!(index.resolve_wait(&root, &request).is_none(), "{ending} must retire pending identity");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn typed_mcp_renewals_restore_yielded_alias_without_guessing_between_threads() {
        let (root, rollout, mut request) = yielded_wait_fixture("typed-results");
        append_rollout(&rollout, call_output("exec-a", json!("Script running with cell ID 55\nOutput:\n")));
        append_rollout(&rollout, json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "type":"McpToolCall","server":"linger","tool":"wait_for_user_input","result":result("mcp-123-1")
        }}}));
        append_rollout(&rollout, json!({"type":"event_msg","payload":{"type":"turn_aborted"}}));
        let mut index = Index::default();
        request.message = "New answer after a previous renewal".into();
        assert_eq!(index.resolve_wait(&root, &request).unwrap().0, "thread-a",
            "typed delivery still proves exact alias ownership after the exec stops");

        let other = root.join("sessions/thread-b.jsonl");
        fs::copy(&rollout, &other).unwrap();
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute("INSERT INTO threads VALUES ('thread-b',?1,?2,2)",
            rusqlite::params![root.join("project").to_string_lossy(), other.to_string_lossy()]).unwrap();
        assert!(index.resolve_wait(&root, &request).is_none(),
            "the same transport alias claimed by two threads is ambiguous");
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn direct_mcp_completion_cannot_impersonate_an_exec_running_wrapper() {
        let (root, rollout, request) = yielded_wait_fixture("direct-mcp-result");
        let args = json!({"sessionId":"mcp-123-1","message":"Completed review","title":"Review result"});
        let call = json!({"type":"response_item","payload":{"type":"function_call","call_id":"direct-wait",
            "name":"mcp__linger__wait_for_user_input","arguments":args.to_string()}});
        fs::write(&rollout, format!("{call}\n")).unwrap();
        let mut index = Index::default();
        assert!(index.resolve_wait(&root, &request).is_some());
        append_rollout(&rollout, call_output("direct-wait", json!("Script running with cell ID 55\nThis is the user's reply.")));
        assert!(index.resolve_wait(&root, &request).is_none(),
            "a direct MCP result is final even when user text resembles an exec wrapper");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chatgpt_wait_identity_survives_large_history_and_partial_appends() {
        use std::io::Write;
        let (root, rollout, request) = yielded_wait_fixture("large-history");
        let mut index = Index::default();
        assert!(index.resolve_wait(&root, &request).is_some());
        append_rollout(&rollout, call_output("exec-a", json!("__TIMEOUT_RENEW__")));
        // Large execution output pushes the saved arguments beyond the old
        // 4 MiB tail. The next call contains only load('delivery').
        append_rollout(&rollout, json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"large-output","output":"x".repeat(4 * 1024 * 1024)
        }}));
        let renewal = json!({"type":"response_item","payload":{
            "type":"custom_tool_call","name":"exec","call_id":"renewal",
            "input":"await tools.mcp__linger__wait_for_user_input(load('delivery'));"
        }}).to_string();
        let split = renewal.len() / 2;
        let mut file = fs::OpenOptions::new().append(true).open(&rollout).unwrap();
        file.write_all(renewal[..split].as_bytes()).unwrap();
        file.flush().unwrap();
        assert!(index.resolve_wait(&root, &request).is_none());
        writeln!(file, "{}", &renewal[split..]).unwrap();
        file.flush().unwrap();
        assert_eq!(index.resolve_wait(&root, &request).map(|owner| owner.0), Some("thread-a".into()));
        // A fresh process must recover the same proof, not just a warm cache.
        assert!(Index::default().resolve_wait(&root, &request).is_some());
        drop(file);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chatgpt_first_send_late_mcp_binding_updates_the_complete_identity_once() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-complete-thread-binding-"));
        for key in ["", "client-new-thread:pending", "local:client-new-thread:pending"] {
            let store = Store::load(root.join(key.replace(':', "-")));
            store.mutate_sessions(|data| {
                data.sessions = serde_json::from_value(json!([{
                    "id":"chatgpt-draft-late-mcp","title":"First question","platform":"chatgpt",
                    "pageThreadId":key,"draft":true,"messages":[]
                }])).unwrap();
            }).unwrap();
            let evidence = HashMap::from([("chatgpt-draft-late-mcp".into(), BTreeSet::from([("confirmed-thread".into(), None)]))]);
            assert_eq!(reconcile(&store, &evidence).unwrap(), 1);
            store.read(|data| {
                let row = &data.sessions.sessions[0];
                assert_eq!(row.extra["pageThreadId"], "confirmed-thread", "key {key:?}");
                assert_eq!(row.extra["chatgptThreadId"], "confirmed-thread");
                assert_eq!(row.extra["draft"], false);
                assert!(super::super::chatgpt_identity::matches(row, "confirmed-thread"));
            });
            assert_eq!(reconcile(&store, &evidence).unwrap(), 0);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn chatgpt_home_wait_identity_merges_without_claiming_a_project() {
        for completed in [false, true] {
            let label = if completed { "home-result" } else { "home-pending" };
            let (root, rollout, request) = yielded_wait_fixture(label);
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap();
            let home = PathBuf::from(home);
            assert_eq!(crate::commands::workspace::claim_from_grok_cli_cwd(&home.to_string_lossy()),
                crate::commands::workspace::WorkspaceClaim::Unknown);
            let db = Connection::open(root.join("state_5.sqlite")).unwrap();
            db.execute("UPDATE threads SET cwd=?1", [home.to_string_lossy().as_ref()]).unwrap();
            if completed {
                append_rollout(&rollout, call_output("exec-a", json!([
                    {"type":"input_text","text":result(&request.session_id).to_string()}
                ])));
            }
            let store = Store::load(root.join("store"));
            let original = "chatgpt-draft-home";
            store.mutate_sessions(|data| {
                data.sessions = serde_json::from_value(json!([
                    {"id":original,"title":"Home chat","platform":"chatgpt",
                     "chatgptThreadId":"thread-a","pageThreadId":"thread-a",
                     "messages":[{"id":"question","role":"user","ts":1,"body":"Review this"}]},
                    {"id":request.session_id,"title":"Temporary chat","platform":"chatgpt",
                     "messages":[{"id":"answer","role":"assistant","ts":2,"body":request.message}]}
                ])).unwrap();
                data.active_session_id = Some(original.into());
            }).unwrap();
            let wait = crate::wait::WaitState::default();
            wait.start_replying_from_user(original, original);
            wait.enqueue(request.clone(), None, None);
            let mut index = Index::default();
            assert_eq!(index.resolve_wait(&root, &request), Some(("thread-a".into(), None)),
                "an exact home-thread call still proves conversation identity");
            let evidence = index.discover(&root).unwrap();
            assert!(reconcile_waits(&store, &wait, &index, evidence).unwrap() > 0);
            store.read(|data| {
                assert_eq!(data.sessions.sessions.len(), 1);
                let row = &data.sessions.sessions[0];
                assert_eq!(row.id, original);
                assert_eq!(row.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["question", "answer"]);
                assert!(super::super::chatgpt_identity::has_alias(row, &request.session_id));
                assert!(row.workspace.is_none());
                assert!(row.workspace_source.is_none(), "identity repair must not stamp project ownership");
            });
            assert_eq!(wait.pending_request_ids(original), [request.request_id.clone()]);
            assert!(!wait.is_replying(original));
            assert_eq!(wait_owner(&store, &request), Some(("thread-a".into(), None)),
                "an echoed alias remains bound without a project");
            let evidence = index.discover(&root).unwrap();
            assert_eq!(reconcile_waits(&store, &wait, &index, evidence).unwrap(), 0);
            // The same pending call in a second home chat must remain ambiguous.
            let other = root.join("sessions/thread-b.jsonl");
            fs::copy(&rollout, &other).unwrap();
            db.execute("INSERT INTO threads VALUES ('thread-b',?1,?2,2)",
                rusqlite::params![home.to_string_lossy(), other.to_string_lossy()]).unwrap();
            assert!(index.resolve_wait(&root, &request).is_none());
            drop(db);
            drop(store);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn chatgpt_delayed_wait_identity_merges_reply_into_original_session() {
        let (root, rollout, request) = yielded_wait_fixture("late-pending");
        let call = fs::read_to_string(&rollout).unwrap();
        fs::write(&rollout, "").unwrap(); // MCP frame arrives before rollout flush.
        let store = Store::load(root.join("store"));
        let original = "chatgpt-draft-original";
        let cwd = crate::commands::workspace::normalize_path(&root.join("project"));
        store.mutate_sessions(|data| {
            data.sessions = serde_json::from_value(json!([
                {"id":original,"title":"Original conversation","platform":"chatgpt",
                 "chatgptThreadId":"thread-a","pageThreadId":"thread-a",
                 "workspace":cwd,"workspace_source":"authoritative","preferredModel":"chosen-model",
                 "messages":[{"id":"question","role":"user","ts":1,"body":"Review this"}]},
                {"id":request.session_id,"title":"Review result","platform":"chatgpt",
                 "messages":[{"id":"answer","role":"assistant","ts":2,"body":request.message}]}
            ])).unwrap();
            data.active_session_id = Some(original.into());
        }).unwrap();
        let wait = crate::wait::WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        wait.start_replying_from_user(original, original);
        wait.enqueue(request.clone(), None, Some(tx));
        let mut index = Index::default();
        assert!(index.resolve_wait(&root, &request).is_none());
        fs::write(&rollout, call).unwrap();
        // Two concurrent threads can produce identical answers and titles.
        // Neither the active row nor the only replying row breaks that tie.
        let other = root.join("sessions/thread-b.jsonl");
        fs::copy(&rollout, &other).unwrap();
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute("INSERT INTO threads VALUES ('thread-b',?1,?2,2)",
            rusqlite::params![cwd, other.to_string_lossy()]).unwrap();
        let evidence = index.discover(&root).unwrap();
        assert_eq!(reconcile_waits(&store, &wait, &index, evidence).unwrap(), 0);
        assert!(wait.is_replying(original));
        assert_eq!(wait.pending_request_ids(&request.session_id), [request.request_id.clone()]);
        db.execute("DELETE FROM threads WHERE id='thread-b'", []).unwrap();
        drop(db);
        let evidence = index.discover(&root).unwrap();
        reconcile_waits(&store, &wait, &index, evidence).unwrap();
        super::super::chatgpt_identity::reconcile(&store, &wait).unwrap();
        store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1, "late exact pending call must repair the split before any MCP result");
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, original);
            assert_eq!(row.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["question", "answer"]);
            assert_eq!(row.extra["preferredModel"], "chosen-model");
        });
        assert!(!wait.is_replying(original));
        assert_eq!(wait.pending_request_ids(original), [request.request_id.clone()]);
        let desktop = crate::commands::app_state_json(&store, Some(&wait), None);
        let phone = crate::mobile::mobile_state_json(&store, &wait, Some(original));
        assert_eq!(desktop["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(phone["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(desktop["waitSnapshot"]["sessionRuntimeStatuses"][original]["status"], "waitingUser");
        assert_eq!(phone["waitSnapshot"]["sessionRuntimeStatuses"][original]["status"], "waitingUser");
        assert!(rx.try_recv().is_err(), "identity repair must not resolve or cancel the blocked tool");
        let evidence = index.discover(&root).unwrap();
        assert_eq!(reconcile_waits(&store, &wait, &index, evidence).unwrap(), 0);
        assert!(wait.resolve_front(original, "Next request".into(), vec![]).is_some());
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            crate::wait::BridgeReply::Resolve { request_id, session_id, text, .. } => {
                assert_eq!(request_id, request.request_id);
                assert_eq!(session_id, original);
                assert_eq!(text, "Next request");
            }
            reply => panic!("unexpected reply: {reply:?}"),
        }
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_typed_linger_deliveries_bind_projects_not_diagnostic_mentions() {
        let output = result("mcp-123-1").to_string();
        let record = json!({"type":"response_item","payload":{"type":"function_call_output",
            "output":[{"type":"input_text","text":output}]}});
        assert_eq!(
            sessions_in_record(&record),
            BTreeSet::from(["mcp-123-1".into()])
        );
        for payload in [
            json!({"type":"message","output":output}),
            json!({"type":"function_call_output","output":json!({"chunk_id":"test","output":output}).to_string()}),
            json!({"type":"function_call_output","output":"sessionId mcp-123-1"}),
        ] {
            assert!(
                sessions_in_record(&json!({"type":"response_item","payload":payload})).is_empty()
            );
        }
    }

    #[test]
    fn chatgpt_first_wait_resolves_pending_calls_before_any_result_and_rejects_ambiguity() {
        let root = std::env::temp_dir().join(format!(
            "linger-chatgpt-pending-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let logs = root.join("sessions");
        fs::create_dir_all(&logs).unwrap();
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT, updated_at INTEGER);",
        )
        .unwrap();
        for (thread, message) in [("thread-a", "项目 A 的答复"), ("thread-b", "项目 B 的答复")]
        {
            let cwd = root.join(thread);
            fs::create_dir_all(&cwd).unwrap();
            let rollout = logs.join(format!("{thread}.jsonl"));
            let args = json!({"message":message, "title":"相同标题"});
            let record = json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call-1","name":"exec","input":format!("const args={args};store('delivery',args);text(await tools.mcp__linger__wait_for_user_input(args));")}});
            fs::write(&rollout, format!("{record}\n")).unwrap();
            db.execute(
                "INSERT INTO threads VALUES (?1,?2,?3,1)",
                rusqlite::params![thread, cwd.to_string_lossy(), rollout.to_string_lossy()],
            )
            .unwrap();
        }
        let request = |message: &str| {
            crate::wait::WaitRequest::from_frame(
                &json!({"payload":{"requestId":"mcp-wait-first","sessionId":"mcp-123-1","mcpClient":"chatgpt","message":message,"title":"相同标题"}}),
            )
        };
        let mut index = Index::default();
        for (thread, message) in [("thread-a", "项目 A 的答复"), ("thread-b", "项目 B 的答复")]
        {
            assert_eq!(
                index.resolve_wait(&root, &request(message)),
                Some((
                    thread.into(),
                    Some(crate::commands::workspace::normalize_path(&root.join(thread)))
                ))
            );
        }
        assert!(index
            .resolve_wait(&root, &request("不存在的答复"))
            .is_none());
        let append = |thread: &str, record: Value| {
            use std::io::Write;
            writeln!(
                fs::OpenOptions::new()
                    .append(true)
                    .open(logs.join(format!("{thread}.jsonl")))
                    .unwrap(),
                "{record}"
            )
            .unwrap();
        };
        // Completion removes the pending match. Saved literal data can bind a
        // subsequent keepalive, even when its exec only contains load().
        append(
            "thread-a",
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call-1","output":"__TIMEOUT_RENEW__"}}),
        );
        assert!(index
            .resolve_wait(&root, &request("项目 A 的答复"))
            .is_none());
        append(
            "thread-a",
            json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call-2","name":"exec","input":"await tools.mcp__linger__wait_for_user_input(load('delivery'));"}}),
        );
        assert_eq!(
            index
                .resolve_wait(&root, &request("项目 A 的答复"))
                .unwrap()
                .0,
            "thread-a"
        );
        append(
            "thread-b",
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"call-3","name":"mcp__linger__wait_for_user_input","arguments":json!({"message":"项目 A 的答复","title":"相同标题"}).to_string()}}),
        );
        assert!(
            index
                .resolve_wait(&root, &request("项目 A 的答复"))
                .is_none(),
            "same answer in two live threads must not guess a project"
        );
        append(
            "thread-b",
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        );
        assert_eq!(
            index
                .resolve_wait(&root, &request("项目 A 的答复"))
                .unwrap()
                .0,
            "thread-a"
        );
        append(
            "thread-a",
            json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
        );
        assert!(index
            .resolve_wait(&root, &request("项目 A 的答复"))
            .is_none());
        drop(db);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn exact_delivery_ownership_restores_distinct_projects_and_rejects_collisions() {
        let root = std::env::temp_dir().join(format!(
            "linger-chatgpt-workspaces-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let a = root.join("project-a");
        let b = root.join("project-b");
        let logs = root.join("sessions");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&logs).unwrap();
        let db = Connection::open(root.join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT, updated_at INTEGER);",
        )
        .unwrap();
        for (thread, cwd, id) in [("thread-a", &a, "mcp-123-1"), ("thread-b", &b, "mcp-456-1")] {
            let rollout = logs.join(format!("{thread}.jsonl"));
            let record = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","output":[{"type":"input_text","text":result(id).to_string()}]}});
            fs::write(&rollout, format!("{record}\npartial last line")).unwrap();
            db.execute(
                "INSERT INTO threads VALUES (?1,?2,?3,1)",
                rusqlite::params![thread, cwd.to_string_lossy(), rollout.to_string_lossy()],
            )
            .unwrap();
        }
        drop(db);
        let store = Store::load(root.join("store"));
        for id in ["mcp-123-1", "mcp-456-1", "mcp-789-1"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store
            .mutate_sessions(|data| {
                for session in &mut data.sessions {
                    session.extra.insert("platform".into(), json!("chatgpt"));
                }
            })
            .unwrap();
        let mut index = Index::default();
        let mut evidence = index.discover(&root).unwrap();
        assert_eq!(reconcile(&store, &evidence).unwrap(), 2);
        assert_eq!(reconcile(&store, &evidence).unwrap(), 0);
        assert_eq!(index.discover(&root).unwrap(), evidence);
        store.read(|data| {
            let rows = &data.sessions.sessions;
            assert_eq!(
                rows[0].workspace.as_deref(),
                Some(crate::commands::workspace::normalize_path(&a).as_str())
            );
            assert_eq!(
                rows[1].workspace.as_deref(),
                Some(crate::commands::workspace::normalize_path(&b).as_str())
            );
            assert!(rows[2].workspace.is_none());
        });
        evidence.insert(
            "mcp-789-1".into(),
            BTreeSet::from([("a".into(), Some("C:/a".into())), ("b".into(), Some("C:/b".into()))]),
        );
        assert_eq!(reconcile(&store, &evidence).unwrap(), 0);
        assert!(result_session(&json!({"structuredContent":{"sessionId":"mcp-789-1"}})).is_none());
    }
}
