//! Desktop event transport: one baseline, then sequenced summary/message deltas.
//! Persistence and the legacy get_state API keep their full-fidelity contract.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};

use crate::autochat::LingerBridge;
use crate::store::{Session, SessionPayload, Store};
use crate::wait::WaitState;

#[path = "desktop_message_versions.rs"]
mod message_versions;
use message_versions::MessageVersions;

type Versions = BTreeMap<String, Vec<(String, String)>>;

pub(crate) fn trace_step(step: &str) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static LINES: AtomicUsize = AtomicUsize::new(0);
    if *ENABLED.get_or_init(|| std::env::var("LINGER_STATE_TRACE").as_deref() == Ok("1"))
        && LINES.fetch_add(1, Ordering::Relaxed) < 128 {
        eprintln!("[desktop-state] {step}");
    }
}

#[derive(Serialize)]
struct Summary<'a> {
    id: &'a str,
    title: &'a str,
    pinned: bool,
    pin_origin: &'a Option<String>,
    workspace: &'a Option<String>,
    workspace_source: &'a Option<String>,
    payload: &'a Option<SessionPayload>,
    title_provisional: bool,
    seed_pending_since: &'a Option<i64>,
    #[serde(flatten)]
    extra: BTreeMap<&'a str,&'a Value>,
}

fn summary(session: &Session, stamps: &[(String, String)]) -> Value {
    let mut row = serde_json::to_value(Summary {
        id: &session.id, title: &session.display_title(), pinned: session.pinned,
        pin_origin: &session.pin_origin, workspace: &session.workspace,
        workspace_source: &session.workspace_source, payload: &session.payload,
        title_provisional: session.title_provisional,
        seed_pending_since: &session.seed_pending_since,
        extra: session.extra.iter().filter(|(key, _)| !matches!(key.as_str(),
            "chatgptNativeFileChanges" | crate::client_accounts::claude::SESSION_ACCOUNT
                | crate::client_accounts::claude::SESSION_CWD | crate::client_accounts::managed::SESSION_ACCOUNT
                | crate::client_accounts::managed::SESSION_CWD
        )).map(|(key, value)| (key.as_str(), value)).collect(),
    }).expect("serializable session summary");
    row.as_object_mut().unwrap().remove("messages");
    if let Some(form) = crate::client_catalog::session_form(session) {
        row["clientForm"] = json!(form);
    }
    let mut hash = Sha256::new();
    for (id, stamp) in stamps {
        hash.update((id.len() as u64).to_le_bytes());
        hash.update(id.as_bytes());
        hash.update(stamp.as_bytes());
    }
    row["messageRevision"] = json!(format!("{:x}", hash.finalize()));
    row["messageCount"] = json!(session.messages.len());
    row["lastMessageTs"] = json!(session.messages.last().map(|m| m.ts));
    row
}

struct Rows {
    summaries: Vec<Value>,
    full: Vec<Value>,
    versions: Versions,
    patches: Vec<Value>,
}

fn project_rows(sessions: &[&Session], previous: &Versions, messages: bool, full: bool, cache: &mut MessageVersions) -> Rows {
    cache.begin();
    let mut rows = Rows { summaries: vec![], full: vec![], versions: BTreeMap::new(), patches: vec![] };
    for session in sessions {
        let mut stamps = Vec::with_capacity(session.messages.len());
        let mut all_messages = Vec::new();
        let mut upserts = Vec::new();
        let old = previous.get(&session.id);
        let mut old_by_id = None;
        let mut autonomy_delivery = session.autonomy_delivery_check();
        for (index, (message, dispatch)) in session.messages_with_dispatch(0).enumerate() {
            let (display, stamp) = cache.project(&session.id, message, dispatch, autonomy_delivery(message));
            if full { all_messages.push(json!(display)); }
            if messages && old.is_none_or(|old| {
                match old.get(index) {
                    Some((id, previous_stamp)) if id == &message.id => previous_stamp != stamp,
                    _ => old_by_id.get_or_insert_with(|| old.iter()
                        .map(|(id, stamp)| (id.as_str(), stamp.as_str())).collect::<HashMap<_, _>>())
                        .get(message.id.as_str()).copied() != Some(stamp),
                }
            }) {
                upserts.push(json!(display));
            }
            stamps.push((message.id.clone(), stamp.to_owned()));
        }
        let meta = summary(session, &stamps);
        if full {
            let mut all = super::data::session_state_fields(session);
            all["messages"] = Value::Array(all_messages);
            for key in ["messageRevision", "messageCount", "lastMessageTs"] { all[key] = meta[key].clone(); }
            rows.full.push(all);
        }
        if messages && old != Some(&stamps) {
            rows.patches.push(json!({
                "sessionId": session.id,
                "order": stamps.iter().map(|(id, _)| id).collect::<Vec<_>>(),
                "upserts": upserts,
            }));
        }
        rows.versions.insert(session.id.clone(), stamps);
        rows.summaries.push(meta);
    }
    cache.finish();
    rows
}

struct Projection { state: Value, full: Option<Value>, versions: Versions, patches: Vec<Value> }

fn project(store: &Store, wait: &WaitState, live: Option<&Value>, previous: &Versions, messages: bool, full: bool) -> Projection {
    trace_step("projection start");
    let mut projected = None;
    // Summary, order and changed bodies are captured under the same store lock.
    let mut state = super::data::app_state_json_projected(store, Some(wait), live, true, |sessions| {
        // Cache lock is separate from the publisher. Every entry checks the
        // complete message, so concurrent/older projections cannot stale it.
        static CACHE: OnceLock<Mutex<MessageVersions>> = OnceLock::new();
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let rows = project_rows(&sessions, previous, messages, full, &mut cache);
        let result = Value::Array(rows.summaries.clone());
        projected = Some(rows);
        trace_step("session rows ready");
        result
    });
    trace_step("core state ready");
    let grok_live = crate::platforms::grok::live();
    if grok_live.as_object().is_some_and(|m| !m.is_empty()) { state["grokLive"] = grok_live; }
    trace_step("grok state ready");
    let rows = projected.expect("session projection ran");
    let full_state = if full {
        let mut value = state.clone();
        let mut full_rows = rows.full;
        for (row, summary) in full_rows.iter_mut().zip(state["sessions"].as_array().into_iter().flatten()) {
            if let Some(metadata) = summary.get("sessionList") { row["sessionList"] = metadata.clone(); }
        }
        value["sessions"] = Value::Array(full_rows);
        Some(value)
    } else { None };
    Projection { state, full: full_state, versions: rows.versions, patches: rows.patches }
}

pub(crate) struct Publisher {
    epoch: String,
    sequence: u64,
    previous: Option<Value>,
    versions: Versions,
    history: VecDeque<(Arc<Value>, usize)>,
    history_bytes: usize,
}

impl Publisher {
    fn new() -> Self {
        Self { epoch: format!("{}-{}", std::process::id(), crate::store::now_ms()), sequence: 0,
            previous: None, versions: BTreeMap::new(), history: VecDeque::new(), history_bytes: 0 }
    }
    fn snapshot(&mut self, projection: Projection) -> Value {
        let state = projection.full.expect("baseline contains messages");
        if self.previous.is_none() {
            self.previous = Some(projection.state);
            self.versions = projection.versions;
        }
        json!({"desktopSync": {"kind":"snapshot","epoch":self.epoch,"sequence":self.sequence},"state":state})
    }
    fn update(&mut self, projection: Projection) -> Option<Arc<Value>> {
        let mut root_patch = Map::new();
        let mut removed_fields = vec![];
        let mut upserts = vec![];
        let mut removed_sessions = vec![];
        let mut order = None;
        let reset = self.previous.is_none();
        if let Some(previous) = &self.previous {
            for (key, value) in projection.state.as_object().unwrap() {
                if key != "sessions" && previous.get(key) != Some(value) { root_patch.insert(key.clone(), value.clone()); }
            }
            for key in previous.as_object().unwrap().keys() {
                if key != "sessions" && projection.state.get(key).is_none() { removed_fields.push(key.clone()); }
            }
            let old: BTreeMap<_, _> = previous["sessions"].as_array().unwrap().iter()
                .filter_map(|row| row["id"].as_str().map(|id| (id, row))).collect();
            let new = projection.state["sessions"].as_array().unwrap();
            let ids: Vec<_> = new.iter().filter_map(|row| row["id"].as_str()).collect();
            for row in new {
                if old.get(row["id"].as_str().unwrap()).copied() != Some(row) { upserts.push(row.clone()); }
            }
            removed_sessions = old.keys().filter(|id| !ids.contains(id)).map(|id| (*id).to_owned()).collect();
            let old_ids: Vec<_> = previous["sessions"].as_array().unwrap().iter().filter_map(|row| row["id"].as_str()).collect();
            if old_ids != ids { order = Some(json!(ids)); }
        }
        let changed = reset || !root_patch.is_empty() || !removed_fields.is_empty() || !upserts.is_empty()
            || !removed_sessions.is_empty() || order.is_some() || !projection.patches.is_empty();
        if !changed { return None; }
        let base = self.sequence;
        self.sequence += 1;
        let mut frame = json!({
            "desktopSync":{"kind":if reset {"reset"} else {"delta"},"epoch":self.epoch,"baseSequence":base,"sequence":self.sequence},
            "rootPatch":root_patch,"removedFields":removed_fields,"sessionUpserts":upserts,
            "removedSessions":removed_sessions,"messagePatches":projection.patches,
        });
        if let Some(order) = order { frame["sessionOrder"] = order; }
        self.previous = Some(projection.state);
        self.versions = projection.versions;
        let frame = Arc::new(frame);
        // Bounded catch-up supports delayed listeners and concurrent windows.
        let bytes = frame.to_string().len();
        self.history.push_back((frame.clone(), bytes));self.history_bytes += bytes;
        while self.history.len() > 64 || (self.history_bytes > 32 * 1024 * 1024 && self.history.len() > 1) {
            if let Some((_, size)) = self.history.pop_front() { self.history_bytes -= size; }
        }
        Some(frame)
    }
    fn catch_up(&self, epoch: &str, sequence: u64) -> Option<Value> {
        if epoch != self.epoch || sequence > self.sequence { return None; }
        if sequence == self.sequence { return Some(json!({"desktopSync":{"kind":"batch"},"frames":[]})); }
        let frames: Vec<_> = self.history.iter().map(|(f, _)| f.as_ref())
            .filter(|f| f["desktopSync"]["sequence"].as_u64().unwrap() > sequence).collect();
        if frames.first()?["desktopSync"]["baseSequence"] != sequence || frames.iter().any(|f| f["desktopSync"]["kind"] == "reset") { return None; }
        Some(json!({"desktopSync":{"kind":"batch"},"frames":frames}))
    }
}

fn publisher() -> &'static Mutex<Publisher> {
    static INSTANCE: OnceLock<Mutex<Publisher>> = OnceLock::new();
    INSTANCE.get_or_init(|| Mutex::new(Publisher::new()))
}

pub(crate) fn emit_state(app: &AppHandle, store: &Store, wait: &WaitState, live: Option<&Value>) -> Result<(), String> {
    if let Some(frame) = update_frame(store, wait, live)? { deliver(app, &frame)?; }
    Ok(())
}

fn update_frame(store: &Store, wait: &WaitState, live: Option<&Value>) -> Result<Option<Arc<Value>>, String> {
    loop {
        let (sequence, versions, initialized) = {
            let p = publisher().lock().map_err(|e| e.to_string())?;
            (p.sequence, p.versions.clone(), p.previous.is_some())
        };
        // No publisher lock is held while reading other runtime/store locks.
        let projection = project(store, wait, live, &versions, initialized, false);
        let mut p = publisher().lock().map_err(|e| e.to_string())?;
        if p.sequence != sequence || p.previous.is_some() != initialized { continue; }
        return Ok(p.update(projection));
    }
}

fn deliver(app: &AppHandle, frame: &Value) -> Result<(), String> {
    // WebView dispatch is external code and must never run under our mutex.
    if let Err(error) = app.emit("linger:state", frame) {
        publisher().lock().map_err(|e| e.to_string())?.previous = None;
        crate::bridge::request_state_push();
        return Err(error.to_string());
    }
    Ok(())
}

#[tauri::command(async)]
pub fn get_desktop_state(
    app: AppHandle, store: State<Store>, wait: State<WaitState>, bridge: State<LingerBridge>,
    known_epoch: Option<String>, known_sequence: Option<u64>,
) -> Result<Value, String> {
    trace_step("request start");
    let live = bridge.composer_live();
    trace_step("composer live ready");
    if let (Some(epoch), Some(sequence)) = (known_epoch, known_sequence) {
        if let Some(frame) = update_frame(&store, &wait, Some(&live))? { deliver(&app, &frame)?; }
        if let Some(frames) = publisher().lock().map_err(|e| e.to_string())?.catch_up(&epoch, sequence) { return Ok(frames); }
    }
    loop {
        let sequence = publisher().lock().map_err(|e| e.to_string())?.sequence;
        let projection = project(&store, &wait, Some(&live), &Versions::new(), false, true);
        let mut p = publisher().lock().map_err(|e| e.to_string())?;
        if p.sequence != sequence { continue; }
        trace_step("baseline ready");
        return Ok(p.snapshot(projection));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session(body: &str) -> Session {
        serde_json::from_value(json!({"id":"s","title":"chat","messages":[{"id":"m","role":"user","ts":1,"body":body}]})).unwrap()
    }
    fn projection(sessions: &[Session], previous: &Versions, messages: bool, full: bool) -> Projection {
        let refs: Vec<_> = sessions.iter().collect();
        let rows = project_rows(&refs, previous, messages, full, &mut MessageVersions::default());
        let state = json!({"sessions":rows.summaries,"activeSessionId":"s","waitSnapshot":{"status":"waiting"}});
        let all = if full { let mut all=state.clone();all["sessions"]=json!(rows.full);Some(all) } else { None };
        Projection { state, full:all, versions:rows.versions, patches:rows.patches }
    }
    #[test]
    fn workflow_question_and_answer_match_in_snapshots_and_deltas() {
        let requirement = "检查 \"登录\"\n并验证修复。";
        let input = json!({"requirement": requirement, "inputs": [{"body": "internal handoff"}]});
        let title = "Linger workflow step: 代码编写";
        let prompt = format!("{title}\nDispatch: dispatch-A\nTask:\n编写代码\n\nInput data (quoted JSON):\n{input}\n\nThis is an automated non-interactive workflow job.");
        let fence = "```linger-workflow-result\n{\"version\":1,\"dispatchId\":\"dispatch-A\",\"status\":\"needs_input\",\"summary\":\"请提供错误日志\",\"review\":null}\n```";
        let mut row = session(&prompt);
        row.title = title.into();
        row.title_provisional = true;
        row.messages[0].extra.insert("workflowDispatchId".into(), json!("dispatch-A"));
        for (id, role, body) in [("a", "assistant", format!("请发一下错误日志。\n\n{fence}")), ("b", "assistant", fence.into()),
                                 ("quote", "user", prompt.clone()), ("sample", "assistant", fence.into())] {
            row.messages.push(serde_json::from_value(json!({"id":id,"role":role,"ts":2,"body":body})).unwrap());
        }
        let view = projection(std::slice::from_ref(&row), &Versions::new(), true, true);
        let session = &view.full.as_ref().unwrap()["sessions"][0];
        assert_eq!(session["title"], "检查 \"登录\"");
        assert_eq!(view.state["sessions"][0]["title"], session["title"]);
        let messages = &session["messages"];
        assert_eq!(view.patches[0]["upserts"], *messages);
        assert_eq!(messages[0]["body"], "代码编写\n编写代码");
        assert_eq!(messages[1]["body"], "请发一下错误日志。");
        assert_eq!(messages[2]["body"], "请提供错误日志");
        assert_eq!(messages[3]["body"], prompt);
        assert_eq!(messages[4]["body"], fence);
        assert_eq!(row.messages[0].body, prompt);

        row.title_provisional = false;
        assert_eq!(row.display_title(), title);
        // A newly imported human turn changes the ownership of the following answer.
        row.messages.swap(1, 3);
        let changes = projection(&[row], &view.versions, true, false);
        assert!(changes.patches[0]["upserts"].as_array().unwrap().iter().any(|m| m["id"] == "b" && m["body"] == fence));
    }
    #[test]
    fn workflow_question_recovers_each_old_delivery_in_the_same_chat() {
        let goal = "整理登录失败的原因";
        let task = "列出复现条件。\n\nInput data (quoted JSON):\n保留该段原文。";
        let first = format!("Linger workflow step: 计划\nDispatch: one\nTask:\n{task}\n\nInput data (quoted JSON):\n{}", json!({"requirement":goal}));
        let second = "Linger workflow step: 评审\nDispatch: two\nTask:\n逐条核对结论。\n\nInput data (quoted JSON):\n{\"inputAttachment\":{}}";
        let correction = "Formatting correction ONLY. Do not execute commands or modify files.";
        let mut row = session(&first);
        row.title = goal.into();
        row.messages[0].extra.insert("workflowDispatchId".into(), json!("one"));
        row.messages[0].extra.insert("workflowQuestion".into(), json!(goal));
        for (id, body) in [("two", second), ("retry", correction)] {
            row.messages.push(serde_json::from_value(json!({
                "id":id, "role":"user", "ts":2, "body":body,
                "workflowDispatchId":id, "workflowQuestion":goal
            })).unwrap());
        }
        let view = projection(std::slice::from_ref(&row), &Versions::new(), true, true);
        let session = &view.full.as_ref().unwrap()["sessions"][0];
        assert_eq!(session["title"], goal);
        let messages = &session["messages"];
        assert_eq!(view.patches[0]["upserts"], *messages);
        assert_eq!(messages[0]["body"], format!("计划\n{task}"));
        assert_eq!(messages[1]["body"], "评审\n逐条核对结论。");
        assert_eq!(messages[2]["body"], "请修正上一条回复的结果格式，保留原交付内容。");
        assert_eq!(row.messages[1].body, second);
    }
    #[test]
    fn workflow_projection_reuses_unchanged_history_and_updates_inserted_turns() {
        let mut row = session("unused");
        let count = 512;
        row.messages = (0..count).flat_map(|i| {
            let dispatch = format!("dispatch-{i}");
            let footer = json!({"version":1,"dispatchId":dispatch,"status":"completed","summary":"Done"});
            [json!({"id":format!("question-{i}"),"role":"user","ts":i,"body":"Check the change",
                    "workflowDispatchId":dispatch,"workflowQuestion":"Check the change"}),
             json!({"id":format!("answer-{i}"),"role":"assistant","ts":i,
                    "body":format!("```linger-workflow-result\n{footer}\n```")})]
                .map(|message| serde_json::from_value(message).unwrap())
        }).collect();
        let mut cache = MessageVersions::default();
        let summary = project_rows(&[&row], &Versions::new(), false, false, &mut cache);
        assert!(summary.full.is_empty());
        let first = project_rows(&[&row], &summary.versions, true, true, &mut cache);
        assert!(first.patches.is_empty());
        assert_eq!(first.full[0]["messages"][count * 2 - 1]["body"], "Done");
        for _ in 0..5 {
            let delta = project_rows(&[&row], &first.versions, true, false, &mut cache);
            assert!(delta.patches.is_empty());
            assert_eq!(delta.summaries, summary.summaries);
        }
        assert_eq!(cache.hashes, count * 2, "unchanged results must reuse their cached projections");

        row.messages.insert(3, serde_json::from_value(json!({
            "id":"imported-human-turn","role":"user","ts":1,"body":"Show the original result"
        })).unwrap());
        let delta = project_rows(&[&row], &first.versions, true, false, &mut cache);
        let upserts = delta.patches[0]["upserts"].as_array().unwrap();
        assert_eq!(upserts.len(), 2);
        assert_eq!(upserts[0]["id"], "imported-human-turn");
        assert_eq!(upserts[1]["id"], "answer-1");
        assert_eq!(upserts[1]["body"], row.messages[4].body);
        assert_eq!(cache.hashes, count * 2 + 2);
    }
    #[test]
    fn autonomy_transcript_compacts_host_deliveries_and_keeps_user_quotes() {
        let protocol="[Linger 主机托管初始化 protocol v1]\n需求：检查\n手机交互\n逻辑goalId=auto-1，requirementRevision=1，generation=1。\n当前为验收准备阶段。";
        let mut row=session(protocol);
        let mut quoted=row.messages[0].clone();
        quoted.id="human".into();
        row.messages.push(quoted);
        row.extra.insert("chatgptNativeDeliveries".into(),json!({"autonomy:old":{"clientUserMessageId":"m","status":"accepted"}}));
        let mut displayed=row.display_messages(0);
        let presented=displayed.next().unwrap();
        assert_eq!(presented.body,"自动执行 · 准备验收\n检查\n手机交互");
        assert_eq!(presented.extra["autonomyControl"],true);
        assert_eq!(displayed.next().unwrap().body,protocol);
        assert_eq!(row.messages[0].body,protocol);
        drop(displayed);
        let views=projection(&[row], &Versions::new(), true, true);
        let full=&views.full.as_ref().unwrap()["sessions"][0]["messages"];
        assert_eq!(full,&views.patches[0]["upserts"]);
        assert_eq!(full[0]["autonomyControl"],true);
        assert_eq!(full[1]["body"],protocol);
    }
    #[test]
    fn autonomy_transcript_preserves_leading_goal_images() {
        let protocol="![shot.png](data:image/png;base64,QUJD)\n\n[Linger 主机托管初始化 protocol v1]\n需求：按图修复按钮\n逻辑goalId=auto-img，requirementRevision=1，generation=1。\n当前为验收准备阶段。";
        let mut row=session(protocol);
        row.messages[0].extra.insert("autonomyControl".into(), json!(true));
        let presented=row.display_messages(0).next().unwrap();
        assert_eq!(presented.body,"![shot.png](data:image/png;base64,QUJD)\n\n自动执行 · 准备验收\n按图修复按钮");
        assert_eq!(presented.extra["autonomyControl"],true);
        assert_eq!(row.messages[0].body,protocol);
    }
    #[test]
    fn legacy_autonomy_ledger_is_scanned_once_per_session_projection() {
        use crate::store::LEGACY_AUTONOMY_ENTRIES_VISITED;

        let protocol = "[Linger 主机托管初始化 protocol v1]\n需求：检查\n逻辑goalId=legacy。";
        let mut row = session(protocol);
        let count = 384;
        let mut ledger = Map::new();
        row.messages = (0..count).map(|index| {
            let mut message = row.messages[0].clone();
            message.id = format!("legacy-{index}");
            let field = if index % 2 == 0 { "messageId" } else { "clientUserMessageId" };
            ledger.insert(format!("autonomy:{index}"), json!({(field): message.id}));
            message
        }).collect();
        let entries = ledger.len();
        row.extra.insert("chatgptNativeDeliveries".into(), Value::Object(ledger));
        let mut cache = MessageVersions::default();
        LEGACY_AUTONOMY_ENTRIES_VISITED.with(|visits| visits.set(0));
        let baseline = project_rows(&[&row], &Versions::new(), false, true, &mut cache);
        assert_eq!(LEGACY_AUTONOMY_ENTRIES_VISITED.with(|visits| visits.replace(0)), entries);
        assert_eq!(baseline.full[0]["messages"][0]["body"], "自动执行 · 继续任务\n检查");
        assert_eq!(baseline.full[0]["messages"][count - 1]["autonomyControl"], true);
        for messages in [false, true, true] {
            let warm = project_rows(&[&row], &baseline.versions, messages, false, &mut cache);
            assert!(warm.patches.is_empty());
            assert_eq!(LEGACY_AUTONOMY_ENTRIES_VISITED.with(|visits| visits.replace(0)), entries);
        }
        assert_eq!(cache.hashes, count);

        row.extra.get_mut("chatgptNativeDeliveries").unwrap().as_object_mut().unwrap().remove("autonomy:0");
        let delta = project_rows(&[&row], &baseline.versions, true, false, &mut cache);
        let upserts = delta.patches[0]["upserts"].as_array().unwrap();
        assert_eq!(upserts.len(), 1);
        assert_eq!(upserts[0]["id"], "legacy-0");
        assert_eq!(upserts[0]["body"], protocol);
        assert_eq!(LEGACY_AUTONOMY_ENTRIES_VISITED.with(|visits| visits.replace(0)), entries - 1);
        println!("legacy-autonomy: {count} messages, {entries} ledger visits per unchanged projection, zero warm hashes");
    }
    #[test]
    fn history_performance_cache_only_hashes_changed_messages() {
        let mut row = session(&"x".repeat(262_144));
        row.messages = (0..128).map(|i| {
            let mut message = row.messages[0].clone();
            message.id = format!("message-{i}");
            message
        }).collect();
        let mut cache = MessageVersions::default();
        let start = std::time::Instant::now();
        let first = project_rows(&[&row], &Versions::new(), false, false, &mut cache);
        let cold = start.elapsed();
        assert_eq!(cache.hashes, 128);
        let start = std::time::Instant::now();
        for _ in 0..5 {
            let next = project_rows(&[&row], &first.versions, true, false, &mut cache);
            assert!(next.patches.is_empty());
        }
        let warm = start.elapsed() / 5;
        row.title = "metadata only".into();
        project_rows(&[&row], &first.versions, true, false, &mut cache);
        assert_eq!(cache.hashes, 128, "metadata changes must reuse every message hash");
        row.messages[63].body.replace_range(123_456..123_457, "y");
        let next = project_rows(&[&row], &first.versions, true, false, &mut cache);
        assert_eq!(cache.hashes, 129);
        assert_eq!(next.patches[0]["upserts"].as_array().unwrap().len(), 1);
        row.messages.reverse();
        let reordered = project_rows(&[&row], &next.versions, true, false, &mut cache);
        assert_eq!(cache.hashes, 129);
        assert_eq!(reordered.patches[0]["upserts"], json!([]));
        let start = std::time::Instant::now();
        for message in &row.messages { std::hint::black_box(message_versions::version(message)); }
        let uncached = start.elapsed();
        println!("history-performance: bytes=33554432 messages=128 cold_ms={:.3} uncached_hash_ms={:.3} warm_projection_ms={:.3} unchanged_hashes=0 edited_hashes=1", cold.as_secs_f64()*1000.0, uncached.as_secs_f64()*1000.0, warm.as_secs_f64()*1000.0);
    }
    #[test]
    fn unchanged_large_history_is_not_broadcast() {
        let rows=vec![session(&"image-data".repeat(500_000))];let mut p=Publisher::new();
        let baseline=p.snapshot(projection(&rows,&p.versions,false,true));
        assert!(baseline["state"]["sessions"][0]["messages"][0]["body"].as_str().unwrap().len()>4_000_000);
        let mut current=projection(&rows,&p.versions,true,false);
        current.state["waitSnapshot"]["status"]=json!("replying");
        let delta=p.update(current).unwrap();
        assert!(delta.to_string().len()<1024);assert_eq!(delta["messagePatches"],json!([]));
        assert!(p.update(projection(&rows,&p.versions,true,false)).is_some());
        assert!(p.update(projection(&rows,&p.versions,true,false)).is_none());
    }
    #[test]
    fn same_length_edits_extra_fields_and_order_are_detected() {
        let mut rows=vec![session("old")];let mut p=Publisher::new();p.snapshot(projection(&rows,&p.versions,false,true));
        rows[0].messages[0].body="new".into();
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["messagePatches"][0]["upserts"][0]["body"],"new");
        rows[0].messages[0].extra.insert("pinned".into(),json!(true));
        assert!(p.update(projection(&rows,&p.versions,true,false)).unwrap()["messagePatches"][0]["upserts"][0]["pinned"].as_bool().unwrap());
        rows[0].messages.clear();
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["messagePatches"][0]["order"],json!([]));
    }
    #[test]
    fn reconnect_catches_up_or_requests_a_baseline() {
        let mut rows=vec![session("a")];let mut p=Publisher::new();p.snapshot(projection(&rows,&p.versions,false,true));
        for i in 0..3 {rows[0].title=format!("title {i}");p.update(projection(&rows,&p.versions,true,false));}
        let batch=p.catch_up(&p.epoch,0).unwrap();assert_eq!(batch["frames"].as_array().unwrap().len(),3);
        assert!(p.catch_up("previous-process",0).is_none());
        p.history.pop_front();assert!(p.catch_up(&p.epoch,0).is_none());
    }
    #[test]
    fn summaries_preserve_metadata_and_omit_message_bodies() {
        let mut row=session("secret history");row.extra.insert("platform".into(),json!("chatgpt"));
        let rows=project_rows(&[&row],&Versions::new(),false,false,&mut MessageVersions::default());
        assert_eq!(rows.summaries[0]["platform"],"chatgpt");
        assert_eq!(rows.summaries[0]["messageCount"],1);
        assert!(rows.summaries[0].get("messages").is_none());
        assert!(!json!(rows.summaries).to_string().contains("secret history"));
    }
    #[test]
    fn message_reordering_does_not_resend_unchanged_bodies() {
        let mut rows=vec![session("first")];
        let mut second=rows[0].messages[0].clone();second.id="second".into();second.body="picture-data".repeat(100_000);
        rows[0].messages.push(second);
        let mut p=Publisher::new();p.snapshot(projection(&rows,&p.versions,false,true));
        rows[0].messages.reverse();
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["messagePatches"][0]["order"],json!(["second","m"]));
        assert_eq!(delta["messagePatches"][0]["upserts"],json!([]));
        assert!(delta.to_string().len()<2048);
    }
    #[test]
    fn session_add_delete_and_metadata_changes_are_explicit() {
        let mut rows=vec![session("body")];let mut p=Publisher::new();p.snapshot(projection(&rows,&p.versions,false,true));
        rows[0].title="renamed".into();
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["sessionUpserts"][0]["title"],"renamed");
        assert!(delta["sessionUpserts"][0].get("messages").is_none());
        assert_eq!(delta["messagePatches"],json!([]));
        let mut next=session("new body");next.id="other".into();rows.push(next);
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["sessionOrder"],json!(["s","other"]));
        assert_eq!(delta["messagePatches"][0]["upserts"][0]["body"],"new body");
        rows.remove(0);
        let delta=p.update(projection(&rows,&p.versions,true,false)).unwrap();
        assert_eq!(delta["removedSessions"],json!(["s"]));
        assert_eq!(delta["sessionOrder"],json!(["other"]));
    }
    #[test]
    fn history_is_bounded_and_stale_windows_require_a_baseline() {
        let mut rows=vec![session("a")];let mut p=Publisher::new();p.snapshot(projection(&rows,&p.versions,false,true));
        for i in 0..70 {rows[0].title=format!("name {i}");p.update(projection(&rows,&p.versions,true,false));}
        assert_eq!(p.history.len(),64);assert!(p.catch_up(&p.epoch,0).is_none());
        assert_eq!(p.catch_up(&p.epoch,69).unwrap()["frames"].as_array().unwrap().len(),1);
        assert_eq!(p.catch_up(&p.epoch,70).unwrap()["frames"],json!([]));
    }
}
