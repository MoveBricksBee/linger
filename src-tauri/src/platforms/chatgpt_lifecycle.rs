//! Provider lifecycle for exact, locally persisted Codex threads. The sidebar
//! is a discovery surface, so its omissions never count as evidence here.
use std::cell::Cell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use tauri::Manager;

use super::{
    chatgpt_desktop as desktop, chatgpt_native as native, chatgpt_workspaces as workspaces,
};
use crate::store::{now_ms, Session, SessionsFile, Store};
use crate::wait::WaitState;

pub(crate) const FIELD: &str = "chatgptLifecycle";
const HOLD: &str = "chatgpt_lifecycle_changed";
const PAUSE_PENDING: &str = "automationPausePending";
const MISSING_GRACE_MS: i64 = 3_000;
// Serialize local observations so older reads cannot override newer writes.
static OBSERVE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
thread_local! { static SEND_REVISION: Cell<Option<u64>> = const { Cell::new(None) }; }

pub(crate) struct SendRevision(Option<u64>);

impl SendRevision {
    pub(crate) fn enter(revision: u64) -> Self {
        Self(SEND_REVISION.replace(Some(revision)))
    }

    pub(super) fn current() -> Option<u64> {
        SEND_REVISION.get()
    }
}

impl Drop for SendRevision {
    fn drop(&mut self) {
        SEND_REVISION.set(self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Active,
    Archived,
    Unverified,
    Unavailable,
    Deleted,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Unverified => "unverified",
            Self::Unavailable => "unavailable",
            Self::Deleted => "deleted",
        }
    }

    fn error(self) -> Option<&'static str> {
        match self {
            Self::Active => None,
            Self::Archived => Some("会话已在 ChatGPT 归档，请恢复原会话后发送"),
            Self::Unverified | Self::Unavailable => Some("暂时无法确认 ChatGPT 原会话，请重新检查"),
            Self::Deleted => Some("原会话已在 ChatGPT 删除，可以带草稿新建会话"),
        }
    }
}

fn extra<'a>(row: &'a Session, key: &str) -> &'a Value {
    row.extra.get(key).unwrap_or(&Value::Null)
}

fn state(marker: &Value) -> State {
    match marker["state"].as_str() {
        Some("archived") => State::Archived,
        Some("unverified") => State::Unverified,
        Some("unavailable") => State::Unavailable,
        Some("deleted") => State::Deleted,
        _ => State::Active,
    }
}

fn pending_pause(marker: &Value) -> Option<u64> {
    match marker.get(PAUSE_PENDING) {
        Some(value) => value.as_u64(),
        // Reconcile existing tombstones from before pauses were durable.
        None if matches!(state(marker), State::Archived | State::Deleted) => marker["revision"].as_u64(),
        None => None,
    }
}

pub(crate) fn deleted(row: &Session) -> bool {
    state(extra(row, FIELD)) == State::Deleted
}

pub(crate) fn closed(row: &Session) -> bool {
    matches!(state(extra(row, FIELD)), State::Archived | State::Deleted)
}

pub(crate) fn is_deleted(store: &Store, id: &str) -> bool {
    let id = id.trim();
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .chain(data.sessions.deleted_sessions.iter().map(|entry| &entry.session))
            .find(|row| row.id == id)
            .is_some_and(deleted)
    })
}

pub(crate) fn guard_history(store: &Store, id: &str) -> Result<(), String> {
    if is_deleted(store, id) {
        return Err("原会话已在 ChatGPT 删除".into());
    }
    Ok(())
}

pub(crate) fn blocked(error: &str) -> bool {
    error.starts_with(HOLD)
}

fn exact_thread(row: &Session) -> Option<&str> {
    if *extra(row, "platform") != "chatgpt" && !desktop::is_chatgpt_id(&row.id) {
        return None;
    }
    let stored = extra(row, "chatgptThreadId")
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let page = extra(row, "pageThreadId")
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| id.strip_prefix("local:").unwrap_or(id));
    let thread = stored.or(page).or_else(|| {
        (*extra(row, "draft") != true)
            .then(|| row.id.strip_prefix("chatgpt-"))
            .flatten()
    })?;
    (desktop::thread_uuid(thread).as_deref() == Some(thread)
        && page
            .is_none_or(|id| id == thread || super::chatgpt_identity::is_provisional_thread_id(id)))
    .then_some(thread)
}

#[derive(Clone)]
struct Target {
    session: String,
    thread: String,
    binding: Option<Value>,
    pristine: bool,
}

impl Target {
    fn of(row: &Session) -> Option<Self> {
        Some(Self {
            session: row.id.clone(),
            thread: exact_thread(row)?.into(),
            binding: row.extra.get(native::ACCOUNT_BINDING).cloned(),
            pristine: *extra(row, "chatgptTransport") == "silent"
                && !row.messages.iter().any(|m| m.role == "user")
                && extra(row, FIELD)["indexed"] != true,
        })
    }

    fn matches(&self, row: &Session) -> bool {
        row.id == self.session
            && exact_thread(row) == Some(self.thread.as_str())
            && row.extra.get(native::ACCOUNT_BINDING) == self.binding.as_ref()
    }

    fn root(&self, store: &Store) -> Option<PathBuf> {
        let root = match &self.binding {
            Some(binding) => crate::client_accounts::chatgpt_profile_directory(store, binding).ok(),
            None => workspaces::root_path(),
        }?;
        root.canonicalize().ok()
    }
}

#[derive(Clone, Copy)]
enum Evidence {
    Active(ArchiveDirectory),
    Archived,
    Missing,
    Unverified,
    Deleted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArchiveDirectory {
    Missing,
    Modified(SystemTime),
}

impl ArchiveDirectory {
    fn read(path: &Path) -> Option<Self> {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => metadata.modified().ok().map(Self::Modified),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Self::Missing),
            _ => None,
        }
    }

    fn marker(self) -> Value {
        match self {
            Self::Missing => json!("missing"),
            Self::Modified(time) => match time.duration_since(UNIX_EPOCH) {
                Ok(stamp) => json!([stamp.as_secs(), stamp.subsec_nanos()]),
                Err(error) => json!(["beforeEpoch", error.duration().as_secs(), error.duration().subsec_nanos()]),
            },
        }
    }
}

struct Index {
    db: Connection,
    has_creator: bool,
    archive_directory: PathBuf,
}

impl Index {
    fn open(root: &Path) -> Option<Self> {
        let db = Connection::open_with_flags(
            workspaces::state_database(root)?,
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?;
        db.busy_timeout(Duration::from_millis(100)).ok()?;
        let has_creator = db
            .prepare("SELECT creator_account_id, creator_user_id FROM threads LIMIT 0")
            .is_ok();
        Some(Self { db, has_creator, archive_directory: root.join("archived_sessions") })
    }

    fn evidence(&self, target: &Target) -> Evidence {
        let archive_before = ArchiveDirectory::read(&self.archive_directory);
        let query = if self.has_creator {
            "SELECT archived, rollout_path, creator_account_id, creator_user_id FROM threads WHERE id=?1"
        } else {
            "SELECT archived, rollout_path, NULL, NULL FROM threads WHERE id=?1"
        };
        let row = self
            .db
            .query_row(query, [&target.thread], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .optional();
        match row {
            Ok(None) => Evidence::Missing,
            Ok(Some((archived, path, account, user))) => {
                if target.binding.as_ref().is_some_and(|binding| {
                    account
                        .as_deref()
                        .is_some_and(|id| Some(id) != binding["accountId"].as_str())
                        || user
                            .as_deref()
                            .is_some_and(|id| Some(id) != binding["userId"].as_str())
                }) {
                    return Evidence::Unverified;
                }
                match archived {
                    1 => Evidence::Archived,
                    0 if Path::new(&path).is_file() => {
                        // Codex moves rollouts through this directory. Its metadata
                        // changes even if both moves happen between index reads.
                        match archive_before {
                            Some(archive) if ArchiveDirectory::read(&self.archive_directory) == Some(archive) => {
                                Evidence::Active(archive)
                            }
                            _ => Evidence::Unverified,
                        }
                    }
                    0 => Evidence::Missing,
                    _ => Evidence::Unverified,
                }
            }
            Err(_) => Evidence::Unverified,
        }
    }
}

fn revision_of(row: &Session) -> u64 {
    extra(row, FIELD)["revision"].as_u64().unwrap_or(0)
}

pub(crate) fn revision(store: &Store, id: &str) -> u64 {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == id)
            .map_or(0, revision_of)
    })
}

fn observation(
    row: &Session,
    thread: &str,
    evidence: Evidence,
    now: i64,
) -> Option<(Value, State)> {
    let old_marker = extra(row, FIELD);
    if deleted(row) {
        return None;
    }
    let old = if old_marker["threadId"] == thread {
        state(old_marker)
    } else {
        State::Active
    };
    let same_thread = old_marker["threadId"] == thread;
    let since = old_marker["missingSince"]
        .as_i64()
        .filter(|_| same_thread)
        .unwrap_or(now);
    let indexed = (same_thread && old_marker["indexed"] == true)
        || matches!(evidence, Evidence::Active(_) | Evidence::Archived);
    let next = match evidence {
        Evidence::Active(_) => State::Active,
        Evidence::Archived => State::Archived,
        Evidence::Deleted => State::Deleted,
        Evidence::Missing if now.saturating_sub(since) >= MISSING_GRACE_MS => State::Unavailable,
        Evidence::Missing if old == State::Archived => State::Archived,
        Evidence::Missing | Evidence::Unverified if old == State::Unavailable => State::Unavailable,
        Evidence::Missing | Evidence::Unverified if old == State::Archived => State::Archived,
        Evidence::Missing | Evidence::Unverified => State::Unverified,
    };
    let fenced = matches!(
        next,
        State::Archived | State::Deleted | State::Unverified | State::Unavailable
    ) && next != old
        && !(old == State::Unverified && next == State::Unavailable);
    let archive_marker = match evidence {
        Evidence::Active(archive) => Some(archive.marker()),
        _ => None,
    };
    // Seed a new proof for older sessions while allowing a newly created draft
    // to acquire its thread during the first send.
    let had_bound_thread = same_thread
        || (*extra(row, "draft") != true && *extra(row, "chatgptTransport") != "silent")
        || row.messages.iter().any(|message| message.role == "user");
    let previous_archive = &old_marker["archiveDirectory"];
    let archive_changed = archive_marker.as_ref().is_some_and(|archive| archive != previous_archive);
    let missed_lifecycle = old == State::Active && had_bound_thread
        && archive_changed;
    let revision = revision_of(row).saturating_add(u64::from(fenced || missed_lifecycle));
    let mut marker = json!({
        "threadId": thread, "state": next.name(), "indexed": indexed,
        "revision": revision
    });
    if let Some(archive) = archive_marker {
        marker["archiveDirectory"] = archive;
    } else if same_thread && !previous_archive.is_null() && !matches!(next, State::Deleted) {
        marker["archiveDirectory"] = previous_archive.clone();
    }
    // A restored thread can already look active when the provider event was
    // missed. Apply the same durable pause before relinquishing the send gate.
    let pause_for_gap = same_thread && archive_changed && (missed_lifecycle
        || !previous_archive.is_null() && matches!(old, State::Unverified | State::Unavailable));
    let pause = if pause_for_gap || matches!(next, State::Archived | State::Deleted) && next != old {
        Some(revision)
    } else {
        pending_pause(old_marker)
    };
    if pause.is_some() || old_marker.get(PAUSE_PENDING).is_some() {
        marker[PAUSE_PENDING] = json!(pause);
    }
    if matches!(evidence, Evidence::Missing) {
        marker["missingSince"] = json!(since);
    }
    (*old_marker != marker).then_some((marker, next))
}

fn enforce_receipt_privacy(receipt: &mut Value) {
    if let Some(fields) = receipt.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "status"
                    | "deliveryId"
                    | "fingerprint"
                    | "deliveryFingerprint"
                    | "threadId"
                    | "turnId"
                    | "clientUserMessageId"
                    | "requestId"
                    | "messageId"
                    | "callerAcknowledged"
                    | "channel"
                    | "localStopped"
                    | "at"
                    | "afterAgentItemId"
            )
        });
    }
}

/// Keep the tombstone and the minimum delivery ledger after a verified
/// permanent deletion. Late ACKs or tool frames can still settle the ledger.
pub(crate) fn redact_deleted(sessions: &mut SessionsFile) {
    for row in sessions.sessions.iter_mut().chain(
        sessions
            .deleted_sessions
            .iter_mut()
            .map(|entry| &mut entry.session),
    ) {
        if !deleted(row) {
            continue;
        }
        row.messages.clear();
        row.payload = None;
        row.title = "已删除的 ChatGPT 会话".into();
        row.title_provisional = false;
        row.pinned = false;
        row.pin_origin = None;
        row.extra.retain(|key, _| {
            matches!(
                key.as_str(),
                FIELD
                    | "platform"
                    | "chatgptThreadId"
                    | "pageThreadId"
                    | "chatgptTransport"
                    | "chatgptSessionAliases"
                    | "chatgptNativeDeliveries"
                    | "chatgptDesktopDeliveries"
                    | "chatgptNativeReceipt"
            ) || key == native::ACCOUNT_BINDING
        });
        if let Some(receipt) = row.extra.get_mut("chatgptNativeReceipt") {
            enforce_receipt_privacy(receipt);
        }
        for key in ["chatgptNativeDeliveries", "chatgptDesktopDeliveries"] {
            if let Some(entries) = row.extra.get_mut(key).and_then(Value::as_object_mut) {
                entries.values_mut().for_each(enforce_receipt_privacy);
            }
        }
    }
}

fn commit(store: &Store, wait: &WaitState, updates: &[(Target, Evidence)]) -> Result<Vec<String>, String> {
    let by_id: HashMap<_, _> = updates
        .iter()
        .map(|(target, evidence)| (target.session.as_str(), (target, *evidence)))
        .collect();
    let changed = store.commit_session_metadata(
        |data| {
            let now = now_ms();
            let mut changed = HashMap::new();
            for row in data
                .sessions
                .iter()
                .chain(data.deleted_sessions.iter().map(|row| &row.session))
            {
                let Some((target, evidence)) = by_id.get(row.id.as_str()) else {
                    continue;
                };
                if target.matches(row) {
                    let was = state(extra(row, FIELD));
                    if let Some((marker, next)) = observation(row, &target.thread, *evidence, now) {
                        changed.insert(row.id.clone(), (marker, was, next, target.thread.clone()));
                    }
                }
            }
            (!changed.is_empty()).then_some(changed)
        },
        |data, changed| {
            for row in data
                .sessions
                .iter_mut()
                .chain(data.deleted_sessions.iter_mut().map(|row| &mut row.session))
            {
                if let Some((marker, ..)) = changed.get(&row.id) {
                    row.extra.insert(FIELD.into(), marker.clone());
                }
            }
            redact_deleted(data);
        },
    )?;
    let Some(changed) = changed else {
        return Ok(Vec::new());
    };
    let mut deleted_sessions = Vec::new();
    for (id, (_, was, next, thread)) in &changed {
        if was == next {
            continue;
        }
        if matches!(next, State::Archived | State::Deleted) {
            if *next == State::Deleted {
                wait.abort_session_waits(id);
            } else {
                wait.retire_chatgpt_waits(id);
            }
            super::chatgpt_decisions::retire_lifecycle(id);
        }
        if *next == State::Deleted {
            super::chatgpt_mirror::forget_history(store, id, thread);
            deleted_sessions.push(id.clone());
        }
    }
    crate::bridge::request_state_push();
    Ok(deleted_sessions)
}

fn settle_pending_pauses(
    store: &Store,
    mut pause: impl FnMut(&str, u64) -> Result<(), String>,
) -> Result<(), String> {
    let pending = store.read(|data| {
        data.sessions.sessions.iter()
            .chain(data.sessions.deleted_sessions.iter().map(|entry| &entry.session))
            .filter_map(|row| pending_pause(extra(row, FIELD)).map(|revision| (row.id.clone(), revision)))
            .collect::<Vec<_>>()
    });
    let mut completed = HashMap::new();
    let mut failure = None;
    for (id, revision) in pending {
        match pause(&id, revision) {
            Ok(()) => { completed.insert(id, revision); }
            Err(error) => { failure.get_or_insert(error); }
        }
    }
    if !completed.is_empty() {
        let same_pause = |row: &Session| completed.get(&row.id).is_some_and(|revision|
            pending_pause(extra(row, FIELD)) == Some(*revision));
        let saved = store.commit_session_metadata(
            |data| data.sessions.iter().chain(data.deleted_sessions.iter().map(|entry| &entry.session))
                .any(same_pause).then_some(()),
            |data, _| {
                for row in data.sessions.iter_mut().chain(data.deleted_sessions.iter_mut().map(|entry| &mut entry.session)) {
                    if same_pause(row) {
                        if let Some(marker) = row.extra.get_mut(FIELD) {
                            marker[PAUSE_PENDING] = Value::Null;
                        }
                    }
                }
            },
        )?;
        if saved.is_some() {
            crate::bridge::request_state_push();
        }
    }
    failure.map_or(Ok(()), Err)
}

fn probe(store: &Store, target: &Target) -> Evidence {
    target
        .root(store)
        .and_then(|root| Index::open(&root))
        .map_or(Evidence::Unverified, |index| index.evidence(target))
}

fn record(
    store: &Store,
    wait: &WaitState,
    session: &str,
    allow_pristine: bool,
) -> Result<(), String> {
    let _serial = OBSERVE.lock();
    let target = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .filter(|row| !deleted(row))
            .and_then(Target::of)
    });
    if let Some(target) = target {
        let evidence = probe(store, &target);
        if !(allow_pristine
            && target.pristine
            && matches!(evidence, Evidence::Missing | Evidence::Unverified))
        {
            commit(store, wait, &[(target, evidence)])?;
        }
    }
    Ok(())
}

pub(crate) fn guard_send(store: &Store, wait: &WaitState, session: &str) -> Result<(), String> {
    record(store, wait, session, true)?;
    guard_cached(store, session)?;
    if let Some(expected) = SendRevision::current() {
        check_revision(store, session, expected)?;
    }
    Ok(())
}

pub(crate) fn guard_cached(store: &Store, session: &str) -> Result<(), String> {
    let reason = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .and_then(|row| {
                let marker = extra(row, FIELD);
                state(marker).error().or_else(|| pending_pause(marker).map(|_| "正在暂停原会话的自动化，请稍后再发送"))
            })
    });
    reason.map_or(Ok(()), |message| Err(format!("{HOLD}: {message}")))
}

pub(crate) fn guard_queued(
    store: &Store,
    wait: &WaitState,
    session: &str,
    expected: u64,
) -> Result<(), String> {
    guard_send(store, wait, session)?;
    check_revision(store, session, expected)
}

fn check_revision(store: &Store, session: &str, expected: u64) -> Result<(), String> {
    if revision(store, session) != expected {
        return Err(format!(
            "{HOLD}: 原会话状态已变化，请检查待发内容后手动发送"
        ));
    }
    Ok(())
}

fn notify(
    store: &Store,
    wait: &WaitState,
    thread: &str,
    session: Option<&str>,
    method: &str,
) -> Result<Vec<String>, String> {
    let evidence = match method {
        "thread/archived" => Some(Evidence::Archived),
        "thread/unarchived" => None,
        "thread/deleted" => Some(Evidence::Deleted),
        _ => return Ok(Vec::new()),
    };
    let _serial = OBSERVE.lock();
    let targets = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .chain(
                data.sessions
                    .deleted_sessions
                    .iter()
                    .map(|row| &row.session),
            )
            .filter(|row| !deleted(row))
            .filter_map(Target::of)
            .filter(|target| {
                target.thread == thread
                    && session.map_or_else(|| target.binding.is_none(), |id| target.session == id)
            })
            .collect::<Vec<_>>()
    });
    let updates = targets
        .into_iter()
        .map(|target| {
            let observed = evidence.unwrap_or_else(|| probe(store, &target));
            (target, observed)
        })
        .collect::<Vec<_>>();
    commit(store, wait, &updates)
}

fn apply_notification(app: &tauri::AppHandle, wait: &WaitState, thread: &str, session: Option<&str>, method: &str) -> Result<(), String> {
    let store = app.state::<Store>();
    for id in notify(&store, wait, thread, session, method)? {
        super::chatgpt_mirror::retire_live(app, &id);
    }
    Ok(())
}

pub(super) fn native_notification(app: &tauri::AppHandle, wait: &WaitState, session: &str, frame: &Value) {
    if let (Some(thread), Some(method)) = (
        frame["params"]["threadId"].as_str(),
        frame["method"].as_str(),
    ) {
        let _ = apply_notification(app, wait, thread, Some(session), method);
    }
}

fn refresh_all(store: &Store, wait: &WaitState) -> Result<(), String> {
    let _serial = OBSERVE.lock();
    let targets = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|row| !deleted(row))
            .filter_map(Target::of)
            .collect::<Vec<_>>()
    });
    let mut profiles = HashMap::new();
    let mut roots = HashMap::new();
    let mut updates = Vec::with_capacity(targets.len());
    for target in targets {
        let binding = target.binding.as_ref().map(Value::to_string);
        let root = roots.entry(binding).or_insert_with(|| target.root(store));
        let evidence = root
            .as_ref()
            .and_then(|root| {
                profiles
                    .entry(root.clone())
                    .or_insert_with(|| Index::open(root))
                    .as_ref()
            })
            .map_or(Evidence::Unverified, |index| index.evidence(&target));
        if target.pristine && matches!(evidence, Evidence::Missing | Evidence::Unverified) {
            continue;
        }
        updates.push((target, evidence));
    }
    commit(store, wait, &updates).map(|_| ())
}

pub(crate) fn request(
    store: &Store,
    wait: &WaitState,
    session: &str,
    action: &str,
    expected: Option<u64>,
) -> Result<Value, String> {
    crate::session_list::guard_visible(store, session)?;
    record(store, wait, session, false)?;
    let lifecycle = || {
        store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|row| row.id == session)
                .map(|row| (extra(row, FIELD).clone(), Target::of(row)))
                .ok_or("找不到原会话".to_owned())
        })
    };
    let (marker, target) = lifecycle()?;
    if action == "check" {
        return Ok(json!({"ok":true,"lifecycle":marker}));
    }
    if action != "restore" {
        return Err("不支持此会话操作".into());
    }
    if state(&marker) == State::Active && target.is_some() {
        return Ok(json!({"ok":true,"lifecycle":marker}));
    }
    if state(&marker) != State::Archived || expected != marker["revision"].as_u64() {
        return Err("会话状态已更新，请刷新后再试".into());
    }
    let target = target.ok_or("无法确认原会话线程")?;
    let restored = if target.binding.is_none() {
        match desktop::restore_archived_thread(&target.thread) {
            Ok(true) => Ok(()),
            Ok(false) => native::restore_archived_thread(store, &target.thread, None),
            Err(error) => Err(error),
        }
    } else {
        native::restore_archived_thread(store, &target.thread, target.binding.as_ref())
    };
    // Confirm after the write, including lost acknowledgements.
    record(store, wait, session, false)?;
    let (marker, current) = lifecycle()?;
    if state(&marker) == State::Active
        && current.is_some_and(|current| current.thread == target.thread)
    {
        return Ok(json!({"ok":true,"lifecycle":marker}));
    }
    restored?;
    Err("恢复结果待确认，请重新检查原会话".into())
}

pub(crate) fn spawn(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("chatgpt-lifecycle".into())
        .spawn(move || {
            let store = app.state::<Store>();
            let wait = app.state::<WaitState>();
            let mut cursor = Value::Null;
            let mut last_pause_error = None;
            loop {
                if let Ok(batch) = desktop::lifecycle_events(&cursor) {
                    for frame in batch["events"].as_array().into_iter().flatten() {
                        let (Some(thread), Some(method)) =
                            (frame["threadId"].as_str(), frame["method"].as_str())
                        else {
                            continue;
                        };
                        if apply_notification(&app, &wait, thread, None, method).is_err() {
                            break;
                        }
                        cursor = json!({"epoch":batch["epoch"],"seq":frame["seq"]});
                    }
                }
                if let Err(error) = refresh_all(&store, &wait) {
                    eprintln!("[chatgpt-lifecycle] state update: {error}");
                }
                let pause_error = settle_pending_pauses(&store, |id, revision| {
                    let replies = crate::busy_auto::disable_for_closed_chat(&store, id);
                    let workflow = crate::workflows::runtime::pause_for_chatgpt_lifecycle(&store, id);
                    let autonomy = crate::session_autonomy_runtime::pause_for_chatgpt_lifecycle(&store, id, revision);
                    replies.and(workflow).and(autonomy)
                }).err();
                if pause_error != last_pause_error {
                    if let Some(error) = &pause_error {
                        eprintln!("[chatgpt-lifecycle] automation pause pending: {error}");
                    }
                    last_pause_error = pause_error;
                }
                std::thread::sleep(Duration::from_millis(1250));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "e7f47d84-5fe9-4f5a-9817-05544afd1192";

    struct Lab {
        root: PathBuf,
        store: Store,
        wait: WaitState,
    }

    impl Lab {
        fn new() -> Self {
            let root = std::env::temp_dir().join(crate::store::gen_id("linger-lifecycle-"));
            let store = Store::load(root.join("linger"));
            Self {
                root,
                store,
                wait: WaitState::default(),
            }
        }

        fn add(&self, id: &str, thread: &str, binding: Option<Value>) -> Target {
            let mut row: Session = serde_json::from_value(json!({
                "id":id, "title":"original", "platform":"chatgpt", "chatgptThreadId":thread, "pageThreadId":thread,
                "messages":[{"id":"q","role":"user","body":"private chat body","ts":1}],
                "chatgptNativeReceipt":{"status":"unknown","text":"private pending copy","images":[{"data":"private image"}]},
                "chatgptDesktopDeliveries":{"accepted-ticket":{"status":"accepted","fingerprint":"proof"}},
                "chatgptNativeFileChanges":[{"diff":"private history"}]
            })).unwrap();
            if let Some(binding) = binding {
                row.extra.insert(native::ACCOUNT_BINDING.into(), binding);
            }
            let target = Target::of(&row).unwrap();
            self.store
                .mutate_sessions(|data| data.sessions.push(row))
                .unwrap();
            target
        }

        fn marker(&self, id: &str) -> Value {
            self.store.read(|data| {
                extra(
                    data.sessions
                        .sessions
                        .iter()
                        .find(|row| row.id == id)
                        .unwrap(),
                    FIELD,
                )
                .clone()
            })
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn chatgpt_lifecycle_uses_exact_index_and_preserves_queue_revision_on_restore() {
        let lab = Lab::new();
        let target = lab.add("chatgpt-test", THREAD, None);
        let remote = lab.root.join("native");
        std::fs::create_dir_all(&remote).unwrap();
        let rollout = remote.join("session.jsonl");
        std::fs::write(&rollout, "{}\n").unwrap();
        let db = Connection::open(remote.join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, archived INTEGER, rollout_path TEXT, updated_at INTEGER);").unwrap();
        db.execute(
            "INSERT INTO threads VALUES (?1,0,?2,0)",
            rusqlite::params![THREAD, rollout.to_str()],
        )
        .unwrap();
        for i in 1..=150 {
            db.execute(
                "INSERT INTO threads VALUES (?1,0,?2,?3)",
                rusqlite::params![i.to_string(), rollout.to_str(), i],
            )
            .unwrap();
        }
        let index = Index::open(&remote).unwrap();
        let apply = || {
            commit(
                &lab.store,
                &lab.wait,
                &[(target.clone(), index.evidence(&target))],
            )
            .unwrap()
        };
        apply();
        assert_eq!(lab.marker(&target.session)["state"], "active");
        let active_revision = revision(&lab.store, &target.session);
        db.execute("UPDATE threads SET archived=1 WHERE id=?1", [THREAD])
            .unwrap();
        apply();
        assert_eq!(lab.marker(&target.session)["state"], "archived");
        assert!(guard_cached(&lab.store, &target.session).is_err());
        assert_eq!(revision(&lab.store, &target.session), active_revision + 1);
        let mut archived = lab.store.read(|data| data.sessions.sessions[0].clone());
        let (first_miss, first_state) =
            observation(&archived, THREAD, Evidence::Missing, 1).unwrap();
        assert_eq!(first_state, State::Archived);
        archived.extra.insert(FIELD.into(), first_miss);
        let (_, later_state) =
            observation(&archived, THREAD, Evidence::Missing, MISSING_GRACE_MS + 1).unwrap();
        assert_eq!(later_state, State::Unavailable);
        db.execute("UPDATE threads SET archived=0 WHERE id=?1", [THREAD])
            .unwrap();
        apply();
        settle_pending_pauses(&lab.store, |_, _| Ok(())).unwrap();
        assert!(guard_cached(&lab.store, &target.session).is_ok());
        let loaded = Store::load(lab.store.dir().to_owned());
        assert_eq!(revision(&loaded, &target.session), active_revision + 1);
    }

    #[test]
    fn chatgpt_lifecycle_unobserved_archive_cycle_holds_existing_queue_after_restart() {
        let lab = Lab::new();
        let target = lab.add("chatgpt-reopened", THREAD, None);
        let remote = lab.root.join("native");
        fs::create_dir_all(&remote).unwrap();
        let active = remote.join("rollout.jsonl");
        fs::write(&active, "{}\n").unwrap();
        let db = Connection::open(remote.join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, archived INTEGER, rollout_path TEXT);").unwrap();
        db.execute("INSERT INTO threads VALUES (?1,0,?2)", rusqlite::params![THREAD, active.to_str()]).unwrap();
        let index = Index::open(&remote).unwrap();
        let observe = |store| commit(store, &lab.wait, &[(target.clone(), index.evidence(&target))]).unwrap();
        lab.store.mutate_settings(|settings| {
            settings.auto_reply_sessions.insert(target.session.clone(), json!({"enabled":true}));
        }).unwrap();
        observe(&lab.store);
        let queued_at = revision(&lab.store, &target.session);
        // Regular rollout writes must not hold automatic delivery.
        fs::write(&active, "{}\n{}\n").unwrap();
        observe(&lab.store);
        assert!(check_revision(&lab.store, &target.session, queued_at).is_ok());

        let archive = remote.join("archived_sessions");
        fs::create_dir(&archive).unwrap();
        let moved = archive.join("rollout.jsonl");
        fs::rename(&active, &moved).unwrap();
        db.execute("UPDATE threads SET archived=1, rollout_path=?2 WHERE id=?1",
            rusqlite::params![THREAD, moved.to_str()]).unwrap();
        fs::rename(&moved, &active).unwrap();
        db.execute("UPDATE threads SET archived=0, rollout_path=?2 WHERE id=?1",
            rusqlite::params![THREAD, active.to_str()]).unwrap();

        let restarted = Store::load(lab.store.dir().to_owned());
        observe(&restarted);
        assert!(check_revision(&restarted, &target.session, queued_at).is_err());
        assert!(check_revision(&restarted, &target.session, queued_at + 1).is_ok());
        observe(&restarted);
        assert_eq!(revision(&restarted, &target.session), queued_at + 1);

        let reloaded = Store::load(restarted.dir().to_owned());
        assert!(guard_cached(&reloaded, &target.session).unwrap_err().contains("暂停"));
        settle_pending_pauses(&reloaded, |id, close_revision| {
            assert_eq!(close_revision, queued_at + 1);
            crate::busy_auto::disable_for_closed_chat(&reloaded, id)
        }).unwrap();
        assert!(guard_cached(&reloaded, &target.session).is_ok(), "new manual messages are available after pausing");
        assert_eq!(reloaded.read(|data| data.settings.auto_reply_sessions[&target.session]["enabled"].clone()), false);
    }

    #[test]
    fn chatgpt_lifecycle_automation_pause_survives_restore_restart_and_failed_write() {
        let lab = Lab::new();
        let target = lab.add("chatgpt-automation", THREAD, None);
        lab.store.mutate_settings(|settings| {
            settings.auto_reply_sessions.insert(target.session.clone(), json!({ "enabled": true }));
        }).unwrap();
        commit(&lab.store, &lab.wait, &[(target.clone(), Evidence::Archived)]).unwrap();

        let restarted = Store::load(lab.store.dir().to_owned());
        commit(&restarted, &lab.wait, &[(target.clone(), Evidence::Active(ArchiveDirectory::Missing))]).unwrap();
        let close_revision = revision(&restarted, &target.session);
        let pause = || guard_cached(&restarted, &target.session).unwrap_err();
        assert!(pause().contains("暂停"));
        assert!(settle_pending_pauses(&restarted, |id, revision| {
            assert_eq!((id, revision), (target.session.as_str(), close_revision));
            Err("temporary pause failure".into())
        }).is_err());
        assert!(pause().contains("暂停"));

        settle_pending_pauses(&restarted, |id, _| crate::busy_auto::disable_for_closed_chat(&restarted, id)).unwrap();
        let reloaded = Store::load(lab.store.dir().to_owned());
        assert!(guard_cached(&reloaded, &target.session).is_ok());
        assert_eq!(reloaded.read(|data| data.settings.auto_reply_sessions[&target.session]["enabled"].clone()), false);
        settle_pending_pauses(&reloaded, |_, _| panic!("completed pause must not replay")).unwrap();
    }

    #[test]
    fn chatgpt_lifecycle_only_explicit_deletion_redacts_and_cannot_revive() {
        let lab = Lab::new();
        let target = lab.add("chatgpt-deleted", THREAD, None);
        let isolated = lab.add(
            "chatgpt-other-profile",
            THREAD,
            Some(json!({"id":"other","userId":"user2","accountId":"account2"})),
        );
        let row = lab.store.read(|data| data.sessions.sessions[0].clone());
        let (first, _) = observation(&row, THREAD, Evidence::Missing, 1).unwrap();
        let mut row = row;
        row.extra.insert(FIELD.into(), first);
        let (next, state) =
            observation(&row, THREAD, Evidence::Missing, MISSING_GRACE_MS + 1).unwrap();
        assert_eq!(state, State::Unavailable);
        assert_eq!(next["revision"], 1);
        commit(
            &lab.store,
            &lab.wait,
            &[(target.clone(), Evidence::Missing)],
        )
        .unwrap();
        assert_eq!(lab.marker(&target.session)["state"], "unverified");
        notify(&lab.store, &lab.wait, THREAD, None, "thread/closed").unwrap();
        assert_eq!(lab.marker(&target.session)["state"], "unverified");
        notify(&lab.store, &lab.wait, THREAD, None, "thread/deleted").unwrap();
        assert_eq!(lab.marker(&target.session)["state"], "deleted");
        assert_eq!(lab.marker(&isolated.session), Value::Null);
        commit(&lab.store, &lab.wait, &[(target.clone(), Evidence::Active(ArchiveDirectory::Missing))]).unwrap();
        lab.store
            .op_append_message(
                &target.session,
                "assistant".into(),
                "late history".into(),
                false,
            )
            .unwrap();
        let loaded = Store::load(lab.store.dir().to_owned());
        loaded.read(|data| {
            let deleted = &data.sessions.sessions[0];
            assert!(super::deleted(deleted));
            assert!(deleted.messages.is_empty());
            assert!(!deleted.extra.contains_key("chatgptNativeFileChanges"));
            assert_eq!(
                extra(deleted, "chatgptNativeReceipt"),
                &json!({"status":"unknown"})
            );
            assert_eq!(
                extra(deleted, "chatgptDesktopDeliveries")["accepted-ticket"]["status"],
                "accepted"
            );
            assert_eq!(data.sessions.sessions[1].messages.len(), 1);
        });
    }

    #[test]
    fn chatgpt_lifecycle_unbound_drafts_and_wrong_creator_do_not_adopt_other_threads() {
        let lab = Lab::new();
        let binding = json!({"id":"account","userId":"alice","accountId":"team"});
        let target = lab.add("chatgpt-bound", THREAD, Some(binding));
        let mut row = lab.store.read(|data| data.sessions.sessions[0].clone());
        row.extra.insert("chatgptThreadId".into(), json!(""));
        row.extra.insert(
            "pageThreadId".into(),
            json!(format!("local:client-new-thread:{THREAD}")),
        );
        assert!(Target::of(&row).is_none());
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, archived INTEGER, rollout_path TEXT, creator_account_id TEXT, creator_user_id TEXT);").unwrap();
        db.execute(
            "INSERT INTO threads VALUES (?1,1,'','other-team','alice')",
            [THREAD],
        )
        .unwrap();
        let index = Index {
            db,
            has_creator: true,
            archive_directory: lab.root.join("archived_sessions"),
        };
        assert!(matches!(index.evidence(&target), Evidence::Unverified));
    }
}
