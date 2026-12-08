//! One local row per exact desktop thread, including draft/discovery/MCP aliases.
use crate::store::{Session, SessionsFile, Store};
use crate::wait::WaitState;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

// The page route omits the sidebar's `local:` namespace. Both keys precede
// the backend UUID and must remain eligible for exact first-send adoption.
pub(super) fn is_provisional_thread_id(id: &str) -> bool {
    id.strip_prefix("local:").unwrap_or(id).starts_with("client-new-thread:")
}

// Every confirmed owner must replace both transport keys atomically. A late
// provisional ACK or a different confirmed thread cannot downgrade that owner.
pub(crate) fn bind_confirmed_thread(session: &mut Session, thread: &str) -> Option<bool> {
    if thread.is_empty() || is_provisional_thread_id(thread) { return None; }
    let known = session.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty());
    let page = session.extra.get("pageThreadId").and_then(Value::as_str).filter(|id| !id.is_empty())
        .map(|id| id.strip_prefix("local:").unwrap_or(id));
    if known.is_some_and(|id| id != thread)
        || page.is_some_and(|id| id != thread && !is_provisional_thread_id(id)) { return None; }
    let mut changed = false;
    for (key, value) in [("chatgptThreadId", json!(thread)), ("pageThreadId", json!(thread)), ("draft", json!(false))] {
        if session.extra.get(key) != Some(&value) {
            session.extra.insert(key.into(), value);
            changed = true;
        }
    }
    Some(changed)
}

pub(crate) fn matches(session: &Session, thread: &str) -> bool {
    let canonical = format!("chatgpt-{thread}");
    if session.id != canonical
        && session.extra.get("platform").and_then(|v| v.as_str()) != Some("chatgpt")
    {
        return false;
    }
    let bindings = ["chatgptThreadId", "pageThreadId"]
        .into_iter()
        .filter_map(|key| session.extra.get(key).and_then(|v| v.as_str()))
        .filter(|id| !id.is_empty())
        .collect::<Vec<_>>();
    !bindings.iter().any(|id| *id != thread)
        && (session.id == canonical || bindings.contains(&thread))
}

pub(crate) fn resolve(data: &SessionsFile, thread: &str) -> Option<String> {
    if data
        .deleted_sessions
        .iter()
        .any(|s| matches(&s.session, thread))
    {
        return None;
    }
    let canonical = format!("chatgpt-{thread}");
    let hits = data
        .sessions
        .iter()
        .filter(|s| matches(s, thread))
        .collect::<Vec<_>>();
    // Only generated transport keys are aliases. Multiple independently named
    // rows or contradictory project claims still require an explicit decision.
    let named = hits
        .iter()
        .filter(|s| !generated(&s.id, thread))
        .collect::<Vec<_>>();
    if named.len() > 1
        || (!named.is_empty()
            && hits
                .iter()
                .any(|s| s.id != canonical && generated(&s.id, thread)))
    {
        return None;
    }
    let workspaces = hits
        .iter()
        .filter(|s| s.workspace_is_authoritative())
        .filter_map(|s| s.workspace.as_deref())
        .collect::<Vec<_>>();
    if let Some(first) = workspaces.first() {
        if workspaces
            .iter()
            .any(|cwd| !crate::commands::same_workspace(first, cwd))
        {
            return None;
        }
    }
    if let [session] = named.as_slice() {
        return Some(session.id.clone());
    }
    // Keep the user-created draft key stable for selection, outbox and watchers.
    hits.iter()
        .min_by_key(|s| {
            (
                if s.id.starts_with("chatgpt-draft-") {
                    0
                } else if crate::cursor_identity::looks_minted(&s.id) {
                    1
                } else {
                    2
                },
                s.id.as_str(),
            )
        })
        .map(|s| s.id.clone())
        .or(Some(canonical))
}

fn generated(id: &str, thread: &str) -> bool {
    id == format!("chatgpt-{thread}")
        || id.starts_with("chatgpt-draft-")
        || crate::cursor_identity::looks_minted(id)
}

pub(crate) fn has_alias(session: &Session, id: &str) -> bool {
    session
        .extra
        .get("chatgptSessionAliases")
        .and_then(|v| v.as_array())
        .is_some_and(|ids| ids.iter().any(|value| value.as_str() == Some(id)))
}

pub(crate) fn resolve_alias(store: &Store, id: &str) -> Option<String> {
    store.read(|data| {
        if data.sessions.sessions.iter().any(|s| s.id == id) {
            return None;
        }
        let rows = data
            .sessions
            .sessions
            .iter()
            .filter(|s| {
                s.extra.get("platform").and_then(|v| v.as_str()) == Some("chatgpt")
                    && has_alias(s, id)
            })
            .collect::<Vec<_>>();
        match rows.as_slice() {
            [row] => Some(row.id.clone()),
            _ => None,
        }
    })
}

fn merge_from(
    data: &mut SessionsFile,
    thread: &str,
    from: &str,
    to: &str,
) -> Option<(String, String)> {
    if from == to
        || !data
            .sessions
            .iter()
            .any(|s| s.id == to && matches(s, thread))
    {
        return None;
    }
    let pos = data
        .sessions
        .iter()
        .position(|s| s.id == from && matches(s, thread))?;
    let source_transport = data.sessions[pos].extra.get("chatgptTransport").and_then(|v| v.as_str());
    let target_transport = data.sessions.iter().find(|s|s.id==to)?.extra.get("chatgptTransport").and_then(|v|v.as_str());
    if source_transport.zip(target_transport).is_some_and(|(a,b)|a!=b) { return None; }
    let source = data.sessions.remove(pos);
    let target = data.sessions.iter_mut().find(|s| s.id == to)?;
    crate::session_list::merge_metadata(target, &source);
    let mut aliases = BTreeSet::from([from.to_owned()]);
    for row in [&source, &*target] {
        if let Some(ids) = row
            .extra
            .get("chatgptSessionAliases")
            .and_then(|v| v.as_array())
        {
            aliases.extend(ids.iter().filter_map(|v| v.as_str()).map(str::to_owned));
        }
    }
    aliases.remove(to);
    target
        .extra
        .insert("chatgptSessionAliases".into(), json!(aliases));
    let mut project_history = Vec::new();
    for row in [&*target, &source] {
        if let Some(history) = row.extra.get("chatgptPreviousWorkspaces").and_then(|v| v.as_array()) {
            for entry in history {
                if !project_history.contains(entry) { project_history.push(entry.clone()); }
            }
        }
    }
    if !project_history.is_empty() {
        target.extra.insert("chatgptPreviousWorkspaces".into(), json!(project_history));
    }
    for message in source.messages {
        let duplicate = target.messages.iter_mut().find(|existing| {
            if existing.id == message.id {
                return true;
            }
            let tag = |m: &crate::store::Message| {
                m.extra
                    .get("chatgptUserItemId")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            };
            if existing.role != message.role {
                return false;
            }
            match (tag(existing), tag(&message)) {
                (Some(a), Some(b)) => a == b,
                _ => {
                    existing.role == "user"
                        && (existing.ts - message.ts).abs() <= 60_000
                        && crate::wait::plain_user_text(&existing.body)
                            == crate::wait::plain_user_text(&message.body)
                }
            }
        });
        if let Some(existing) = duplicate {
            for (key, value) in message.extra {
                existing.extra.entry(key).or_insert(value);
            }
        } else {
            target.messages.push(message);
        }
    }
    target.messages.sort_by_key(|m| m.ts);
    // A user may have edited the discovered row while the original draft was
    // unbound. Keep that newer, unapplied selection as one complete bundle.
    if source.extra.get("chatgptPendingModelOptions").and_then(|v| v.as_bool()) == Some(true)
        && target.extra.get("chatgptPendingModelOptions").and_then(|v| v.as_bool()) != Some(true)
    {
        for (key, value) in &source.extra {
            if key.starts_with("preferred") || key.starts_with("chatgptPendingModel") {
                target.extra.insert(key.clone(), value.clone());
            }
        }
    }
    for (key, value) in source.extra {
        if target
            .extra
            .get(&key)
            .map_or(true, |v| v.is_null() || v.as_str() == Some(""))
        {
            target.extra.insert(key, value);
        }
    }
    target.pinned |= source.pinned;
    if target.pin_origin.is_none() {
        target.pin_origin = source.pin_origin;
    }
    if target.workspace.is_none() {
        target.workspace = source.workspace;
        target.workspace_source = source.workspace_source;
    }
    if target.payload.is_none() {
        target.payload = source.payload;
    }
    if target.title == to {
        target.title = source.title;
        target.title_provisional = source.title_provisional;
    }
    if data.active_session_id.as_deref() == Some(from) {
        data.active_session_id = Some(to.to_owned());
    }
    Some((from.to_owned(), to.to_owned()))
}

#[cfg(test)]
fn merge(data: &mut SessionsFile, thread: &str) -> Option<(String, String)> {
    let to = resolve(data, thread)?;
    merge_from(data, thread, &format!("chatgpt-{thread}"), &to)
}

pub(crate) fn reconcile(store: &Store, wait: &WaitState) -> Result<usize, String> {
    // Database IO must stay outside the store write lock. Only conflicting
    // generated aliases need independent project evidence.
    let conflicts = store.read(|data| {
        data.sessions.sessions.iter().filter_map(|row| {
            let thread = row.extra.get("chatgptThreadId")?.as_str()?;
            let cwd = row.workspace.as_deref()?;
            (matches(row, thread) && generated(&row.id, thread)
                && data.sessions.sessions.iter().any(|other| matches(other, thread)
                    && generated(&other.id, thread) && other.workspace.as_deref()
                        .is_some_and(|path| !crate::commands::same_workspace(cwd, path))))
                .then(|| thread.to_owned())
        }).collect::<BTreeSet<_>>()
    });
    let owners = super::chatgpt_workspaces::thread_workspaces(&conflicts);
    reconcile_with_workspaces(store, wait, &owners)
}

fn reconcile_with_workspaces(store: &Store, wait: &WaitState, owners: &HashMap<String, String>) -> Result<usize, String> {
    // Remove waits from an earlier user turn before they can retire the live
    // reader of the newer turn. File/database IO stays outside the store lock.
    let discarded = super::chatgpt_wait_turn::discard_stale_waits(store, wait);
    let ((merged, recovered, repaired), retired) = store.mutate_sessions_if_dirty(|data| {
        let mut repaired = 0;
        for (thread, cwd) in owners {
            let rows = data.sessions.iter().filter(|s| matches(s, thread)).collect::<Vec<_>>();
            if rows.len() < 2 || rows.iter().any(|s| !generated(&s.id, thread))
                || data.deleted_sessions.iter().any(|s| matches(&s.session, thread)) { continue; }
            for row in data.sessions.iter_mut().filter(|s| matches(s, thread)) {
                if row.workspace.as_deref().is_some_and(|old| crate::commands::same_workspace(old, cwd)) { continue; }
                // Retain the original project claim for diagnosis and recovery.
                let previous = json!({"workspace":row.workspace,"workspace_source":row.workspace_source});
                let history = row.extra.entry("chatgptPreviousWorkspaces").or_insert_with(|| json!([]));
                if let Some(history) = history.as_array_mut() {
                    if !history.contains(&previous) { history.push(previous); }
                }
                row.workspace = Some(cwd.clone());
                row.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
                repaired += 1;
            }
        }
        let recovered = recover_unbound_first_sends(data);
        let threads = data
            .sessions
            .iter()
            .filter_map(|s| {
                s.extra
                    .get("chatgptThreadId")
                    .or_else(|| s.extra.get("pageThreadId"))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        s.id.strip_prefix("chatgpt-")
                            .filter(|v| !v.starts_with("draft-"))
                            .map(str::to_owned)
                    })
            })
            .collect::<BTreeSet<_>>();
        let mut merged = Vec::new();
        let mut retired = Vec::new();
        for thread in threads {
            let Some(to) = resolve(data, &thread) else {
                continue;
            };
            let waiting = data.sessions.iter().any(|s| matches(s, &thread)
                && !wait.pending_request_ids(&s.id).is_empty());
            if waiting {
                for row in data.sessions.iter().filter(|s| matches(s, &thread)) {
                    super::chatgpt_desktop::retire_waiting_reply_watch(&row.id);
                    retired.push(row.id.clone());
                }
            }
            let sources = data
                .sessions
                .iter()
                .filter(|s| s.id != to && matches(s, &thread))
                // A send watcher still owns its source key until completion.
                .filter(|s| !super::chatgpt_desktop::is_generating(&s.id))
                .map(|s| s.id.clone())
                .collect::<Vec<_>>();
            for from in sources {
                if let Some(pair) = merge_from(data, &thread, &from, &to) {
                    merged.push(pair);
                }
            }
        }
        let dirty = repaired > 0 || recovered > 0 || !merged.is_empty();
        (((merged, recovered, repaired), retired), dirty)
    })?;
    for (from, to) in &merged {
        wait.merge_session_alias(from, to);
        crate::busy_auto::rekey_session(store, from, to);
    }
    let mut cleared = 0;
    for id in retired {
        super::chatgpt_desktop::settle_waiting_reply_steps(&id);
        let target = resolve_alias(store, &id).unwrap_or(id);
        cleared += usize::from(wait.end_replying_if_waiting(&target));
    }
    Ok(merged.len() + recovered + repaired + cleared + discarded)
}

// A send can be accepted before the sidebar publishes any thread key. The old
// transport then saved an empty binding forever. Recover only a mutually unique
// first-send echo: authoritative project, complete payload and a 60s window.
// Titles, the active page and bare workspace equality are never evidence.
fn recover_unbound_first_sends(data: &mut SessionsFile) -> usize {
    recover_first_sends(data, None)
}

// The rollout user event is exact identity evidence. Adopt it before inserting
// a discovery row, so no state snapshot can expose an avoidable duplicate.
pub(super) fn adopt_incoming_first_send(data: &mut SessionsFile, incoming: &Session) -> usize {
    let Some(thread) = incoming.extra.get("chatgptThreadId").and_then(|v| v.as_str()) else { return 0; };
    let item = incoming.messages.first().and_then(|m| m.extra.get("chatgptUserItemId"));
    // A new user event in an existing conversation is not its first-send echo.
    if data.sessions.iter().filter(|s| matches(s, thread)).any(|s|
        !generated(&s.id, thread) || s.messages.iter().filter(|m| m.role == "user")
            .any(|m| m.extra.get("chatgptUserItemId") != item)) { return 0; }
    recover_first_sends(data, Some(incoming))
}

fn same_image_payloads(sent: &[Value], incoming: &[Value]) -> bool {
    !sent.is_empty() && sent.len() == incoming.len() && sent.iter().zip(incoming).all(|(a, b)| {
        if a["mimeType"] != b["mimeType"] { return false; }
        let decode = |image: &Value| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str()?).ok()?;
            (!bytes.is_empty()).then_some(bytes)
        };
        match (decode(a), decode(b)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    })
}

fn first_send_payload_matches(receipt: &str, original: &str, incoming: &str) -> bool {
    let normalized = |body: &str| body.replace("\r\n", "\n").trim().to_owned();
    let (text, images) = crate::wait::split_embedded_images(original);
    if images.is_empty() { return normalized(receipt) == normalized(incoming); }
    let (receipt_text, receipt_images) = crate::wait::split_embedded_images(receipt);
    if receipt_text != text {
        // Older receipts can include exact local attachment paths. Preserve
        // their full-payload equality rule; plain text alone cannot claim images.
        let has_path_image = receipt.lines().any(|line| line.trim().strip_prefix("![")
            .and_then(|line| line.split_once("]("))
            .and_then(|(_, path)| path.strip_suffix(')'))
            .is_some_and(|path| !path.trim().is_empty()));
        return receipt_images.is_empty() && has_path_image && normalized(receipt) == normalized(incoming);
    }
    if !receipt_images.is_empty() && !same_image_payloads(&images, &receipt_images) { return false; }
    // The phone places attachments before the text; the desktop renames them
    // and places them after it. Compare every image's MIME and decoded bytes in
    // order, preserving the text instead of dropping attachments to guess.
    let (incoming_text, incoming_images) = crate::wait::split_embedded_images(incoming);
    text == incoming_text && same_image_payloads(&images, &incoming_images)
}

fn recover_first_sends(data: &mut SessionsFile, incoming: Option<&Session>) -> usize {
    let mut candidates = Vec::new();
    for draft in &data.sessions {
        if !draft.id.starts_with("chatgpt-draft-")
            || draft.extra.get("chatgptTransport").and_then(|v|v.as_str()) == Some("silent")
            || draft.extra.get("platform").and_then(|v| v.as_str()) != Some("chatgpt")
            || draft.workspace_source.as_deref() != Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
            || draft.extra.get("chatgptThreadId").and_then(|v| v.as_str()).is_some_and(|id| !id.is_empty())
            || draft.extra.get("pageThreadId").and_then(|v| v.as_str())
                .is_some_and(|id| !id.is_empty() && !is_provisional_thread_id(id))
        {
            continue;
        }
        let users = draft.messages.iter().filter(|m| m.role == "user").collect::<Vec<_>>();
        let [user] = users.as_slice() else { continue; };
        if user.extra.contains_key("chatgptUserItemId") { continue; }
        let receipt = draft.extra.get("chatgptFirstSend");
        let body = receipt.and_then(|v| v["body"].as_str()).unwrap_or(&user.body);
        // Legacy image bubbles contain data URLs while the client receives
        // local attachment paths. Never drop attachments to guess an identity.
        if receipt.is_none() && body.contains("![") { continue; }
        let at = receipt.and_then(|v| v["at"].as_i64()).unwrap_or(user.ts);
        if at <= 0 || (body.trim().is_empty() && crate::wait::split_embedded_images(&user.body).1.is_empty()) { continue; }
        let mut threads = BTreeSet::new();
        for row in data.sessions.iter().chain(incoming) {
            let Some(thread) = row.extra.get("chatgptThreadId").and_then(|v| v.as_str()).filter(|id| !id.is_empty()) else { continue; };
            if !matches(row, thread) || !generated(&row.id, thread)
                || row.id.starts_with("chatgpt-draft-")
                || row.workspace_source.as_deref() != Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
                || !draft.workspace.as_deref().zip(row.workspace.as_deref())
                    .is_some_and(|(a, b)| crate::commands::same_workspace(a, b))
            { continue; }
            let Some(first) = row.messages.iter().find(|m| m.role == "user") else { continue; };
            if !first.extra.contains_key("chatgptUserItemId")
                || first.ts.abs_diff(at) > 60_000
                || !first_send_payload_matches(body, &user.body, &first.body)
            { continue; }
            // A thread already owned by another draft is not an orphan echo.
            if data.sessions.iter().any(|s| s.id.starts_with("chatgpt-draft-") && matches(s, thread)) { continue; }
            if resolve(data, thread).is_some() { threads.insert(thread.to_owned()); }
        }
        candidates.extend(threads.into_iter().map(|thread| (draft.id.clone(), thread)));
    }
    let mut recovered = 0;
    for (id, thread) in &candidates {
        if incoming.is_some_and(|row| row.extra.get("chatgptThreadId").and_then(|v| v.as_str()) != Some(thread.as_str())) {
            continue;
        }
        if candidates.iter().filter(|(other, _)| other == id).count() != 1
            || candidates.iter().filter(|(_, other)| other == thread).count() != 1 { continue; }
        let item = data.sessions.iter().chain(incoming).filter(|s| matches(s, thread))
            .filter_map(|s| s.messages.iter().find(|m| m.role == "user"))
            .find_map(|m| m.extra.get("chatgptUserItemId").cloned().map(|item| (item, m.ts)));
        let draft = data.sessions.iter_mut().find(|s| s.id == *id).unwrap();
        if bind_confirmed_thread(draft, thread) != Some(true) { continue; }
        if let (Some(user), Some((item, at))) = (draft.messages.iter_mut().find(|m| m.role == "user"), item) {
            user.extra.insert("chatgptUserItemId".into(), item);
            user.ts = user.ts.min(at);
        }
        recovered += 1;
    }
    recovered
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn row(id: &str, thread: &str, messages: serde_json::Value) -> Session {
        serde_json::from_value(json!({"id":id,"title":"Same title","platform":"chatgpt","chatgptThreadId":thread,"pageThreadId":thread,"messages":messages})).unwrap()
    }
    fn orphan(id: &str, body: &str, at: i64) -> Session {
        let mut session = row(id, "", json!([
            {"id":format!("{id}-user"),"role":"user","ts":at,"body":body}
        ]));
        session.extra.insert("draft".into(), json!(true));
        session.workspace = Some("C:/projects/late-binding".into());
        session.workspace_source = Some("authoritative".into());
        session
    }
    fn echo(thread: &str, body: &str, at: i64) -> Session {
        let mut session = row(&format!("chatgpt-{thread}"), thread, json!([
            {"id":format!("{thread}-user"),"role":"user","ts":at,"body":body,"chatgptUserItemId":format!("{thread}-item")},
            {"id":format!("{thread}-answer"),"role":"assistant","ts":at+1000,"body":"Published answer"}
        ]));
        session.workspace = Some("C:/projects/late-binding".into());
        session.workspace_source = Some("authoritative".into());
        session
    }
    #[test]
    fn chatgpt_client_draft_first_send_adopts_both_native_local_key_formats() {
        for prefix in ["client-new-thread:", "local:client-new-thread:"] {
            let mut draft = orphan("chatgpt-draft-local-key", "Exact first payload", 100_000);
            // The native send was accepted before it published a backend UUID.
            draft.extra.insert("draft".into(), json!(false));
            draft.extra.insert("pageThreadId".into(), json!(format!("{prefix}70e53605-4014-4f57-91da-9215aeee0572")));
            draft.extra.insert("chatgptFirstSend".into(), json!({"body":"Exact first payload","at":100_000}));
            let incoming = echo("native-thread", "Exact first payload\n", 104_000);
            let mut data = SessionsFile { sessions: vec![draft.clone()], ..Default::default() };
            assert_eq!(adopt_incoming_first_send(&mut data, &incoming), 1, "{prefix}");
            assert_eq!(data.sessions.len(), 1);
            assert_eq!(resolve(&data, "native-thread").as_deref(), Some(draft.id.as_str()));
            assert_eq!(data.sessions[0].extra["pageThreadId"], "native-thread");
            assert_eq!(data.sessions[0].messages[0].extra["chatgptUserItemId"], "native-thread-item");

            // The same evidence also repairs a duplicate already saved to disk.
            let mut data = SessionsFile { sessions: vec![draft, incoming], ..Default::default() };
            assert_eq!(recover_unbound_first_sends(&mut data), 1, "{prefix}");
            assert!(merge(&mut data, "native-thread").is_some());
            assert_eq!(data.sessions.len(), 1);
            assert_eq!(data.sessions[0].messages.len(), 2);
            assert_eq!(data.sessions[0].messages[0].id, "chatgpt-draft-local-key-user");
            assert!(has_alias(&data.sessions[0], "chatgpt-native-thread"));
        }
    }
    #[test]
    fn chatgpt_incoming_first_send_binds_without_inserting_a_discovery_row() {
        let original = orphan("chatgpt-draft-incoming", "Exact first payload", 100_000);
        let incoming = echo("incoming", "Exact first payload", 101_000);
        let mut data = SessionsFile { sessions: vec![original.clone()], ..Default::default() };
        adopt_incoming_first_send(&mut data, &incoming);
        assert_eq!(data.sessions.len(), 1);
        assert_eq!(data.sessions[0].id, original.id);
        assert_eq!(resolve(&data, "incoming").as_deref(), Some(original.id.as_str()));
        assert_eq!(data.sessions[0].messages[0].extra["chatgptUserItemId"], "incoming-item");
        let mut ambiguous = original.clone();
        ambiguous.id = "chatgpt-draft-another".into();
        let mut data = SessionsFile { sessions: vec![original, ambiguous], ..Default::default() };
        adopt_incoming_first_send(&mut data, &incoming);
        assert!(data.sessions.iter().all(|s| s.extra["chatgptThreadId"] == ""));
        let mut existing = echo("incoming", "Earlier unrelated opening", 90_000);
        existing.messages[0].extra.insert("chatgptUserItemId".into(), json!("earlier-item"));
        let mut data = SessionsFile { sessions: vec![orphan("chatgpt-draft-later", "Exact first payload", 100_000), existing], ..Default::default() };
        assert_eq!(adopt_incoming_first_send(&mut data, &incoming), 0, "a later turn in an existing thread is not a new thread's echo");
        assert_eq!(data.sessions[0].extra["draft"], true);
    }

    #[test]
    fn chatgpt_unbound_first_send_recovers_legacy_draft_and_keeps_newer_settings_and_wait() {
        let dir = std::env::temp_dir().join(format!("linger-orphan-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let mut draft = orphan("chatgpt-draft-legacy", "Exact first prompt", 100_000);
        draft.extra.insert("preferredEffort".into(), json!("xhigh"));
        let mut discovered = echo("late", "Exact first prompt\n", 122_000);
        discovered.extra.insert("preferredEffort".into(), json!("high"));
        discovered.extra.insert("chatgptPendingModelOptions".into(), json!(true));
        store.mutate_sessions(|data| {
            data.sessions = vec![draft, discovered];
            data.active_session_id = Some("chatgpt-late".into());
        }).unwrap();
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":"chatgpt-late","requestId":"late-wait","mcpClient":"chatgpt","message":"Published answer"
        }})), None, Some(tx));
        assert_eq!(reconcile(&store, &wait).unwrap(), 2);
        assert_eq!(reconcile(&store, &wait).unwrap(), 0);
        assert_eq!(wait.pending_request_ids("chatgpt-draft-legacy"), vec!["late-wait"]);
        wait.resolve_front("chatgpt-draft-legacy", "Followup".into(), vec![]);
        assert!(matches!(rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), crate::wait::BridgeReply::Resolve { .. }));
        drop(store);
        let restored = Store::load(dir.clone());
        restored.read(|d| {
            assert_eq!(d.sessions.sessions.len(), 1);
            let row = &d.sessions.sessions[0];
            assert_eq!(row.id, "chatgpt-draft-legacy");
            assert_eq!(row.messages.len(), 2);
            assert_eq!(row.messages[0].id, "chatgpt-draft-legacy-user");
            assert_eq!(row.messages[0].extra["chatgptUserItemId"], "late-item");
            assert_eq!(row.extra["preferredEffort"], "high");
            assert_eq!(row.extra["draft"], false);
            assert!(has_alias(row, "chatgpt-late"));
            assert_eq!(d.sessions.active_session_id.as_deref(), Some(row.id.as_str()));
        });
        drop(restored);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn chatgpt_unbound_first_send_requires_mutual_uniqueness() {
        for sessions in [
            vec![orphan("chatgpt-draft-one", "Same", 100_000), orphan("chatgpt-draft-two", "Same", 100_000), echo("one", "Same", 101_000)],
            vec![orphan("chatgpt-draft-one", "Same", 100_000), echo("one", "Same", 101_000), echo("two", "Same", 102_000)],
            // The first draft matches both threads, the second only thread two.
            // Filtering ambiguous drafts first would incorrectly adopt two.
            vec![orphan("chatgpt-draft-one", "Same", 100_000), orphan("chatgpt-draft-two", "Same", 180_000), echo("one", "Same", 101_000), echo("two", "Same", 150_000)],
        ] {
            let mut data = SessionsFile { sessions, ..Default::default() };
            assert_eq!(recover_unbound_first_sends(&mut data), 0);
        }
    }
    #[test]
    fn chatgpt_unbound_first_send_rejects_weak_or_conflicting_evidence() {
        for variant in 0..8 {
            let mut draft = orphan("chatgpt-draft-guard", "Same prompt", 100_000);
            let mut imported = echo("guard", "Same prompt", 101_000);
            match variant {
                0 => imported.workspace = Some("C:/another/project".into()),
                1 => imported.messages[0].ts = 161_000,
                2 => { imported.messages[0].extra.clear(); },
                3 => draft.workspace_source = None,
                4 => { draft.messages.push(draft.messages[0].clone()); },
                5 => { draft.extra.insert("pageThreadId".into(), json!("already-bound")); },
                6 => { imported.extra.insert("pageThreadId".into(), json!("conflicting-thread")); },
                _ => { draft.messages[0].body.push_str("\n![image](data:image/png;base64,AAAA)"); },
            }
            let mut data = SessionsFile { sessions: vec![draft, imported], ..Default::default() };
            assert_eq!(recover_unbound_first_sends(&mut data), 0, "variant {variant}");
        }
    }
    #[test]
    fn chatgpt_unbound_first_send_receipt_matches_full_image_payload_and_preserves_original_bubble() {
        let mut draft = orphan("chatgpt-draft-image", "![original](data:image/png;base64,AAAA)\n\nDescribe", 180_000);
        draft.extra.insert("chatgptFirstSend".into(), json!({"body":"Describe\n![image](C:/exact/image.png)","at":100_000}));
        let imported = echo("image", "Describe\n![image](C:/exact/image.png)\n", 110_000);
        let mut data = SessionsFile { sessions: vec![draft, imported], ..Default::default() };
        assert_eq!(recover_unbound_first_sends(&mut data), 1);
        assert!(merge(&mut data, "image").is_some());
        assert_eq!(data.sessions[0].messages.len(), 2);
        assert_eq!(data.sessions[0].messages[0].role, "user", "A slow send acknowledgement cannot sort the answer before its question");
        assert!(data.sessions[0].messages.iter().any(|m| m.body.contains("data:image/png;base64,AAAA")));
        let mut wrong = orphan("chatgpt-draft-wrong-image", "Describe", 100_000);
        wrong.extra.insert("chatgptFirstSend".into(), json!({"body":"Describe\n![image](C:/different/image.png)","at":100_000}));
        let mut data = SessionsFile { sessions: vec![wrong, echo("image", "Describe\n![image](C:/exact/image.png)", 110_000)], ..Default::default() };
        assert_eq!(recover_unbound_first_sends(&mut data), 0);
    }

    #[test]
    fn chatgpt_first_send_image_bytes_recover_missing_and_provisional_keys_with_history_and_wait() {
        for (index, key) in ["", "client-new-thread:image-key", "local:client-new-thread:image-key"].into_iter().enumerate() {
            let dir = std::env::temp_dir().join(crate::store::gen_id("linger-image-first-send-"));
            let store = Store::load(dir.clone());
            let id = "chatgpt-draft-original-image";
            let thread = format!("image-first-send-{index}");
            let original_body = "![IMG_7021.jpeg](data:image/jpeg;base64,aW1hZ2U=)\n\n绿色框中的按钮是否过于大了";
            let mut draft = orphan(id, original_body, 109_000);
            draft.extra.insert("pageThreadId".into(), json!(key));
            draft.extra.insert("chatgptFirstSend".into(), json!({"body":"绿色框中的按钮是否过于大了","at":100_000}));
            draft.extra.insert("preferredModel".into(), json!("chosen-model"));
            let mut native = echo(&thread, "绿色框中的按钮是否过于大了\r\n![codex-clipboard.jpeg](data:image/jpeg;base64,aW1hZ2U=)", 101_000);
            native.messages.push(serde_json::from_value(json!({
                "id":"followup","role":"user","body":"Apply those sizes","ts":103_000
            })).unwrap());
            store.mutate_sessions(|data| {
                data.sessions = vec![draft, native];
                data.active_session_id = Some(format!("chatgpt-{thread}"));
            }).unwrap();
            let wait = WaitState::default();
            let (tx, rx) = std::sync::mpsc::channel();
            wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
                "sessionId":format!("chatgpt-{thread}"),"requestId":"image-wait",
                "mcpClient":"chatgpt","message":"Published answer"
            }})), None, Some(tx));
            assert_eq!(reconcile(&store, &wait).unwrap(), 2, "key {key:?}");
            assert_eq!(reconcile(&store, &wait).unwrap(), 0);
            assert_eq!(wait.pending_request_ids(id), vec!["image-wait"]);
            wait.resolve_front(id, "Next instruction".into(), vec![]);
            assert!(matches!(rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), crate::wait::BridgeReply::Resolve { .. }));
            drop(store);
            let restored = Store::load(dir.clone());
            restored.read(|data| {
                assert_eq!(data.sessions.sessions.len(), 1);
                assert_eq!(data.sessions.active_session_id.as_deref(), Some(id));
                let row = &data.sessions.sessions[0];
                assert_eq!(row.id, id);
                assert_eq!(row.extra["preferredModel"], "chosen-model");
                assert_eq!(row.extra["chatgptThreadId"], thread);
                assert!(has_alias(row, &format!("chatgpt-{thread}")));
                assert_eq!(row.messages.len(), 3);
                assert_eq!(row.messages[0].id, format!("{id}-user"));
                assert_eq!(row.messages[0].body, original_body);
                assert_eq!(row.messages[0].extra["chatgptUserItemId"], format!("{thread}-item"));
                assert_eq!(row.messages[1].body, "Published answer");
                assert_eq!(row.messages[2].id, "followup");
            });
            drop(restored);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn chatgpt_first_send_image_bytes_require_complete_unambiguous_attachment_evidence() {
        let a = "![phone-a](data:image/png;base64,aW1hZ2U=)";
        let b = "![phone-b](data:image/png;base64,b3RoZXI=)";
        for text in ["Explain this image", ""] {
            let mut draft = orphan("chatgpt-draft-two-images", &format!("{a}\n\n{b}\n\n{text}"), 100_000);
            draft.extra.insert("chatgptFirstSend".into(), json!({"body":text,"at":100_000}));
            let renamed = format!("{text}\n![native-a](data:image/png;base64,aW1hZ2U=)\n![native-b](data:image/png;base64,b3RoZXI=)");
            let incoming = echo("image-bytes", &renamed, 101_000);
            let mut data = SessionsFile { sessions: vec![draft.clone()], ..Default::default() };
            assert_eq!(adopt_incoming_first_send(&mut data, &incoming), 1, "text {text:?}");
            for wrong in [
                text.to_owned(), // Same words without the actual attachments.
                format!("{text}\n{a}"), // A missing image.
                format!("{text}\n{b}\n{a}"), // Changed image order.
                format!("{text}\n{a}\n{a}"), // Same names, different bytes.
                renamed.replace("image/png", "image/jpeg"),
                format!("Changed words\n{a}\n{b}"),
                format!("{text}\n{a}\n![remote](https://example.test/photo.png)"),
                format!("{text}\n{a}\n![broken](data:image/png;base64,not-base64!)"),
            ] {
                let mut data = SessionsFile { sessions: vec![draft.clone()], ..Default::default() };
                assert_eq!(adopt_incoming_first_send(&mut data, &echo("wrong", &wrong, 101_000)), 0, "{wrong}");
            }
            let mut other_draft = draft.clone();
            other_draft.id = "chatgpt-draft-competing-image".into();
            let mut data = SessionsFile { sessions: vec![draft.clone(), other_draft], ..Default::default() };
            assert_eq!(adopt_incoming_first_send(&mut data, &incoming), 0, "Two identical drafts stay ambiguous");
            let mut data = SessionsFile { sessions: vec![draft, incoming, echo("other-image-thread", &renamed, 101_000)], ..Default::default() };
            assert_eq!(recover_unbound_first_sends(&mut data), 0, "Two identical threads stay ambiguous");
        }
        let mut broken = orphan("chatgpt-draft-broken-image", "![phone](data:image/png;base64,not-base64!)\n\nExplain", 100_000);
        broken.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":100_000}));
        let mut data = SessionsFile { sessions: vec![broken], ..Default::default() };
        assert_eq!(adopt_incoming_first_send(&mut data,
            &echo("invalid-image", "Explain\n![native](data:image/png;base64,not-base64!)", 101_000)), 0);
    }
    #[test]
    fn discovery_fallback_merges_into_bound_draft_without_losing_user_data() {
        let mut draft = row(
            "chatgpt-draft-1",
            "thread",
            json!([
                {"id":"phone-user","role":"user","ts":1000,"body":"Same prompt"},
                {"id":"answer","role":"assistant","ts":3000,"body":"Saved answer"}
            ]),
        );
        draft
            .extra
            .insert("preferredModel".into(), json!("chosen-model"));
        let fallback = row(
            "chatgpt-thread",
            "thread",
            json!([
                {"id":"desktop-user","role":"user","ts":2000,"body":"Same prompt\n","chatgptUserItemId":"u1"},
                {"id":"another-turn","role":"user","ts":5000,"body":"Same prompt","chatgptUserItemId":"u2"}
            ]),
        );
        let mut data = SessionsFile {
            sessions: vec![draft, fallback],
            active_session_id: Some("chatgpt-thread".into()),
            ..Default::default()
        };
        assert!(merge(&mut data, "thread").is_some());
        assert_eq!(data.sessions.len(), 1);
        let kept = &data.sessions[0];
        assert_eq!(kept.messages.len(), 3);
        assert_eq!(kept.messages[0].id, "phone-user");
        assert_eq!(kept.messages[0].extra["chatgptUserItemId"], "u1");
        assert_eq!(kept.extra["preferredModel"], "chosen-model");
        assert_eq!(data.active_session_id.as_deref(), Some("chatgpt-draft-1"));
        assert!(merge(&mut data, "thread").is_none());
    }
    #[test]
    fn same_titles_different_threads_or_conflicting_bindings_are_not_merged() {
        let mut data = SessionsFile {
            sessions: vec![
                row("chatgpt-a", "a", json!([])),
                row("chatgpt-draft-1", "b", json!([])),
            ],
            ..Default::default()
        };
        assert!(merge(&mut data, "a").is_none());
        data.sessions[1]
            .extra
            .insert("pageThreadId".into(), json!("a"));
        assert!(merge(&mut data, "a").is_none());
        data.sessions[1]
            .extra
            .insert("chatgptThreadId".into(), json!("a"));
        data.sessions
            .push(row("independent-local-chat", "a", json!([])));
        data.sessions
            .push(row("another-independent-chat", "a", json!([])));
        assert!(merge(&mut data, "a").is_none());
        assert_eq!(data.sessions.len(), 4);
    }

    #[test]
    fn draft_discovery_and_mcp_alias_merge_preserves_a_pending_wait() {
        let dir = std::env::temp_dir().join(format!(
            "linger-three-aliases-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let store = Store::load(dir.clone());
        store
            .mutate_sessions(|data| {
                data.sessions = vec![
                    row("chatgpt-draft-1", "a", json!([])),
                    row("chatgpt-a", "a", json!([])),
                    row("mcp-42-1", "a", json!([])),
                ]
            })
            .unwrap();
        let wait = WaitState::default();
        let request = crate::wait::WaitRequest::from_frame(
            &json!({"payload":{"sessionId":"mcp-42-1","requestId":"live-alias-wait","mcpClient":"chatgpt","message":"Published answer"}}),
        );
        wait.enqueue(request, None, None);
        wait.start_replying_from_user("chatgpt-a", "chatgpt-a");
        assert_eq!(reconcile(&store, &wait).unwrap(), 2);
        store.read(|d| assert_eq!(d.sessions.sessions.len(), 1));
        assert_eq!(
            wait.pending_request_ids("chatgpt-draft-1"),
            vec!["live-alias-wait".to_owned()]
        );
        assert!(wait.pending_request_ids("mcp-42-1").is_empty());
        assert!(!wait.is_replying("chatgpt-draft-1"));
        assert_eq!(
            resolve_alias(&store, "mcp-42-1").as_deref(),
            Some("chatgpt-draft-1")
        );
        assert_eq!(reconcile(&store, &wait).unwrap(), 0);
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn chatgpt_alias_merge_keeps_live_reply_channel_and_survives_reload() {
        let dir = std::env::temp_dir().join(format!(
            "linger-alias-channel-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let store = Store::load(dir.clone());
        let mut draft = row(
            "chatgpt-draft-channel",
            "channel",
            json!([
                {"id":"phone","role":"user","ts":1000,"body":"Question"},
                {"id":"saved","role":"assistant","ts":3000,"body":"Saved answer"}
            ]),
        );
        draft
            .extra
            .insert("preferredModel".into(), json!("chosen-model"));
        let mut mcp = row(
            "mcp-43-1",
            "channel",
            json!([
                {"id":"mcp-answer","role":"assistant","ts":4000,"body":"Latest answer"}
            ]),
        );
        mcp.pinned = true;
        store.mutate_sessions(|data| {
            data.sessions = vec![draft, row("chatgpt-channel", "channel", json!([
                {"id":"desktop","role":"user","ts":2000,"body":"Question\n","chatgptUserItemId":"u1"}
            ])), mcp];
            data.active_session_id = Some("chatgpt-channel".into());
        }).unwrap();
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let request = crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":"mcp-43-1","requestId":"alias-channel-wait","mcpClient":"chatgpt","message":"Latest answer"
        }}));
        wait.enqueue(request, None, Some(tx));
        assert_eq!(reconcile(&store, &wait).unwrap(), 2);
        assert_eq!(
            wait.resolve_front("chatgpt-draft-channel", "Next question".into(), vec![])
                .as_deref(),
            Some("alias-channel-wait")
        );
        match rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap() {
            crate::wait::BridgeReply::Resolve {
                session_id, text, ..
            } => {
                assert_eq!(session_id, "chatgpt-draft-channel");
                assert_eq!(text, "Next question");
            }
            reply => panic!("unexpected reply: {reply:?}"),
        }
        drop(store);
        let restored = Store::load(dir.clone());
        restored.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.messages.len(), 3);
            assert_eq!(row.messages[0].extra["chatgptUserItemId"], "u1");
            assert_eq!(row.extra["preferredModel"], "chosen-model");
            assert!(row.pinned);
            assert!(has_alias(row, "mcp-43-1"));
            assert!(has_alias(row, "chatgpt-channel"));
            assert_eq!(
                data.sessions.active_session_id.as_deref(),
                Some("chatgpt-draft-channel")
            );
        });
        drop(restored);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_alias_merge_rejects_conflicting_authoritative_projects() {
        let mut a = row("chatgpt-draft-project", "project", json!([]));
        let mut b = row("chatgpt-project", "project", json!([]));
        a.workspace = Some("C:/projects/one".into());
        b.workspace = Some("C:/projects/two".into());
        a.workspace_source = Some("authoritative".into());
        b.workspace_source = Some("authoritative".into());
        let mut data = SessionsFile {
            sessions: vec![a, b],
            ..Default::default()
        };
        assert!(resolve(&data, "project").is_none());
        assert!(merge(&mut data, "project").is_none());
        assert_eq!(data.sessions.len(), 2);
    }

    #[test]
    fn chatgpt_project_conflict_repair_preserves_messages_settings_waits_and_channels() {
        let dir = std::env::temp_dir().join(format!("linger-project-aliases-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let mut draft = row("chatgpt-draft-conflict", "conflict", json!([
            {"id":"phone","role":"user","ts":1000,"body":"Question"}
        ]));
        draft.workspace = Some("C:/projects/intended".into());
        draft.workspace_source = Some("authoritative".into());
        draft.extra.insert("preferredModel".into(), json!("chosen-model"));
        let mut discovered = row("chatgpt-conflict", "conflict", json!([
            {"id":"desktop","role":"user","ts":2000,"body":"Question\n","chatgptUserItemId":"u1"}
        ]));
        discovered.workspace = Some("C:/projects/actual".into());
        discovered.workspace_source = Some("authoritative".into());
        let mut mcp = row("mcp-45-1", "conflict", json!([
            {"id":"answer","role":"assistant","ts":3000,"body":"Published answer"}
        ]));
        mcp.workspace = discovered.workspace.clone();
        mcp.workspace_source = discovered.workspace_source.clone();
        store.mutate_sessions(|data| {
            data.sessions = vec![draft, discovered, mcp];
            data.active_session_id = Some("mcp-45-1".into());
        }).unwrap();
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        for (request, session) in [("first", "mcp-45-1"), ("second", "chatgpt-conflict")] {
            wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
                "sessionId":session,"requestId":request,"mcpClient":"chatgpt","message":"Published answer"
            }})), None, Some(tx.clone()));
        }
        for id in ["chatgpt-draft-conflict", "chatgpt-conflict"] {
            wait.start_replying_from_user(id, id);
            super::super::chatgpt_desktop::test_set_generating(id, true);
        }
        // No external evidence: keep the conflict and live readers untouched.
        assert_eq!(reconcile_with_workspaces(&store, &wait, &HashMap::new()).unwrap(), 0);
        assert!(super::super::chatgpt_desktop::is_generating("chatgpt-conflict"));
        let owners = HashMap::from([("conflict".into(), "C:/projects/actual".into())]);
        assert_eq!(reconcile_with_workspaces(&store, &wait, &owners).unwrap(), 3);
        assert_eq!(wait.pending_request_ids("chatgpt-draft-conflict"), vec!["first", "second"]);
        for id in ["chatgpt-draft-conflict", "chatgpt-conflict", "mcp-45-1"] {
            assert!(!wait.is_replying(id));
            assert!(!super::super::chatgpt_desktop::is_generating(id));
        }
        assert_eq!(wait.snapshot(None)["sessionRuntimeStatuses"]["chatgpt-draft-conflict"]["status"], "waitingUser");
        // A desktop poll already in flight cannot resurrect a removed alias or
        // replace the survivor's MCP answer after the watcher was retired.
        for id in ["chatgpt-conflict", "chatgpt-draft-conflict"] {
            store.op_settle_turn_assistant_while(id, "Stale native response".into(), ||
                super::super::chatgpt_desktop::is_generating(id)).unwrap();
        }
        assert_eq!(reconcile_with_workspaces(&store, &wait, &owners).unwrap(), 0);
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)), "merging never resolves or cancels either live channel");
        // Existing ChatGPT reply semantics select the latest wait only when
        // the user actually replies; consolidation itself retains both.
        assert_eq!(wait.resolve_front("chatgpt-draft-conflict", "Followup".into(), vec![]).as_deref(), Some("second"));
        assert!(!wait.end_replying_if_waiting("chatgpt-draft-conflict"), "late cleanup cannot stop the user's next turn");
        assert!(wait.is_replying("chatgpt-draft-conflict"));
        match rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap() {
            crate::wait::BridgeReply::Resolve { request_id, session_id, text, .. } => {
                assert_eq!(request_id, "second");
                assert_eq!(session_id, "chatgpt-draft-conflict");
                assert_eq!(text, "Followup");
            }
            reply => panic!("unexpected reply: {reply:?}"),
        }
        match rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap() {
            crate::wait::BridgeReply::Resolve { request_id, session_id, text, .. } => {
                assert_eq!(request_id, "first");
                assert_eq!(session_id, "chatgpt-draft-conflict");
                assert!(text.starts_with("__WAIT_SUPERSEDED__"));
            }
            reply => panic!("unexpected reply: {reply:?}"),
        }
        drop(store);
        let restored = Store::load(dir.clone());
        restored.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, "chatgpt-draft-conflict");
            assert_eq!(row.workspace.as_deref(), Some("C:/projects/actual"));
            assert_eq!(row.extra["chatgptPreviousWorkspaces"][0]["workspace"], "C:/projects/intended");
            assert_eq!(row.extra["preferredModel"], "chosen-model");
            assert_eq!(row.messages.len(), 2);
            assert_eq!(row.messages[0].id, "phone");
            assert_eq!(row.messages[0].body, "Question");
            assert_eq!(row.messages[0].extra["chatgptUserItemId"], "u1");
            assert_eq!(row.messages[1].body, "Published answer");
            assert!(has_alias(row, "mcp-45-1"));
            assert!(has_alias(row, "chatgpt-conflict"));
            assert_eq!(data.sessions.active_session_id.as_deref(), Some(row.id.as_str()));
        });
        drop(restored);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_pending_wait_retires_surviving_reader_without_aliases() {
        let dir = std::env::temp_dir().join(format!("linger-wait-reader-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        store.mutate_sessions(|data| data.sessions.push(row("chatgpt-wait-reader", "wait-reader", json!([])))).unwrap();
        let wait = WaitState::default();
        wait.start_replying_from_user("chatgpt-wait-reader", "chatgpt-wait-reader");
        super::super::chatgpt_desktop::test_set_generating("chatgpt-wait-reader", true);
        wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":"chatgpt-wait-reader","requestId":"reader-wait","mcpClient":"chatgpt"
        }})), None, None);
        reconcile_with_workspaces(&store, &wait, &HashMap::new()).unwrap();
        assert!(!super::super::chatgpt_desktop::is_generating("chatgpt-wait-reader"));
        assert_eq!(wait.pending_request_ids("chatgpt-wait-reader"), vec!["reader-wait"]);
        assert!(!wait.is_replying("chatgpt-wait-reader"));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn chatgpt_alias_merge_preserves_explicit_stop_on_either_key() {
        for stopped in ["mcp-44-1", "chatgpt-draft-stopped"] {
            let dir = std::env::temp_dir().join(format!(
                "linger-alias-stop-{stopped}-{}-{}",
                std::process::id(),
                crate::store::now_ms()
            ));
            let store = Store::load(dir.clone());
            store
                .mutate_sessions(|data| {
                    data.sessions = vec![
                        row("chatgpt-draft-stopped", "stopped", json!([])),
                        row("mcp-44-1", "stopped", json!([])),
                    ]
                })
                .unwrap();
            let wait = WaitState::default();
            wait.start_replying_from_user("mcp-44-1", "mcp-44-1");
            wait.abort_session_waits(stopped);
            assert_eq!(reconcile(&store, &wait).unwrap(), 1);
            assert!(wait.blocks_new_wait("chatgpt-draft-stopped"));
            assert!(!wait.is_replying("chatgpt-draft-stopped"));
            drop(store);
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
