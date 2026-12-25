//! 会话族 + 消息 + 设置命令的真实实现（Phase 1 步骤 2/3）。
//! 入参键名与 tauriBridge 契约逐字对齐（`.linger-reference/command-contracts.md` §7.1）；
//! Tauri 自动做 camelCase(JS) ↔ snake_case(Rust) 参数名转换。

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{Manager, State};

use crate::autochat::{normalize_composer_mode, LingerBridge};
use crate::bridge::request_state_push;
use crate::store::{SessionPayload, Settings, Store};
use crate::wait::WaitState;

fn log_cmd(name: &str, detail: &str) {
    if super::logging_enabled() {
        eprintln!("[cmd] {name} {detail}");
    }
}

/// Public session frames omit native file archives and delivery image copies.
/// The transcript owns the displayed image; recovery reads the receipt from the store.
pub(crate) fn session_state_json(session:&crate::store::Session)->Value{
    let mut row = session_state_fields(session);
    row["messages"] = Value::Array(session.display_messages(0).map(|message| json!(message)).collect());
    row
}

pub(crate) fn session_state_fields(session:&crate::store::Session)->Value{
    let mut row=json!({"id":session.id,"title":session.display_title(),"pinned":session.pinned,
        "pin_origin":session.pin_origin,"workspace":session.workspace,"payload":session.payload});
    if let Some(value)=&session.workspace_source{row["workspace_source"]=json!(value);}
    if session.title_provisional{row["title_provisional"]=json!(true);}
    if let Some(value)=session.seed_pending_since{row["seed_pending_since"]=json!(value);}
    if let Some(row) = row.as_object_mut() {
        for (key, value) in &session.extra {
            let projected = match (key.as_str(), value) {
                ("chatgptNativeFileChanges" | "chatgptDesktopDeliveries" | "antigravityDeliveries"
                    | "antigravityStopAttempt" | "antigravityWorkflowTurn" | "antigravityRunObservation"
                    | "grokBotJournalPending" | "grokBotJournalReceipts" | "grokBotSendQueue", _) => continue,
                (crate::client_accounts::claude::SESSION_ACCOUNT | crate::client_accounts::claude::SESSION_CWD
                    | crate::client_accounts::managed::SESSION_ACCOUNT | crate::client_accounts::managed::SESSION_CWD, _) => continue,
                (crate::platforms::chatgpt_native::ACCOUNT_BINDING, _) => json!({"id": value["id"]}),
                ("chatgptNativeRolloutPath", _) if session.extra.contains_key(crate::platforms::chatgpt_native::ACCOUNT_BINDING) => continue,
                ("chatgptNativeReceipt", Value::Object(receipt)) => Value::Object(
                    receipt.iter()
                        .filter(|(field, _)| field.as_str() != "images")
                        .map(|(field, value)| (field.clone(), value.clone()))
                        .collect(),
                ),
                _ => value.clone(),
            };
            row.insert(key.clone(), projected);
        }
    }
    if let Some(form) = crate::client_catalog::session_form(session) {
        row["clientForm"] = json!(form);
    }
    row
}

/// get_state 返回形状（applyState 消费）：
/// sessions / activeSessionId / settings / bridgeConnected / waitSnapshot 必给；
/// bridgeCwd / bridgePort 有值时附带，供诊断与前端状态展示使用。
pub fn app_state_json(
    store: &Store,
    wait: Option<&WaitState>,
    composer_live: Option<&Value>,
) -> Value {
    app_state_json_projected(store, wait, composer_live, false, |sessions| {
        Value::Array(sessions.into_iter().map(session_state_json).collect())
    })
}

pub(crate) fn app_state_json_projected(
    store: &Store,
    wait: Option<&WaitState>,
    composer_live: Option<&Value>,
    cached_runtime: bool,
    project: impl FnOnce(Vec<&crate::store::Session>) -> Value,
) -> Value {
    let wait_bridge_cwd = wait.and_then(|w| w.bridge_cwd());
    super::desktop_state::trace_step("workspace lookup");
    // 缓存命中时零磁盘 I/O：避免每次 get_state（每个用户操作）/ 每帧 bridge 广播 /
    // 每个自动对话 tick 都重新读取解析 Cursor storage.json 并 stat 规则文件。
    let (workspace, rules_status) =
        super::workspace::workspace_and_rules_for_state(wait_bridge_cwd.as_deref());
    super::desktop_state::trace_step("workspace ready");

    // 单锁内直接把持久化载荷序列化为 Value，省掉 snapshot() 在此热路径上对
    // 整库（全部会话 + 全部消息）的那次额外深拷贝。
    // Other Bot accounts stay on disk. This payload omits grok-bot rows whose
    // botAccountId is set and differs from the signed-in account. Unstamped
    // rows stay visible until backfill writes the stamp.

    let current_account = crate::platforms::grok_bot::cached_signed_in_account();
    let chatgpt_accounts = crate::client_accounts::chatgpt_account_overview(store);
    let (mut sessions, settings, hidden_active, recycle_versions, hidden_ids) = store.read(|d| {
        let (visible, hidden_rows): (Vec<_>, Vec<_>) = d.sessions.sessions.iter()
            .partition(|session| crate::session_list::visible(session, current_account.as_deref()));
        let hidden = match d.sessions.active_session_id.as_deref() {
            Some(id) if !visible.iter().any(|session| session.id == id) => Some(id.to_string()),
            _ => None,
        };
        (
            project(visible),
            serde_json::to_value(&d.settings).unwrap_or(Value::Null),
            hidden,
            json!(d.sessions.visible_recycle_versions(current_account.as_deref())),
            hidden_rows.into_iter().map(|row| row.id.clone()).collect::<std::collections::BTreeSet<_>>(),
        )
    });
    if let Some(rows) = sessions.as_array_mut() {
        for row in rows {
            chatgpt_accounts.stamp_session(row);
        }
    }
    if let Some(hidden_id) = hidden_active {
        let still =
            store.read(|d| d.sessions.active_session_id.as_deref() == Some(hidden_id.as_str()));
        if still {
            let _ = store.op_set_active(None);
        }
    }
    // 整库序列化要几秒。活动会话若用序列化开始时的 id，版本号却在锁放开之后再读，
    // 侧栏点击已经把版本抬上去了，这一帧仍带着点之前的会话。界面大约两秒后就被拉回去。
    let (active_session_id, active_revision) = store.read(|d| {
        (
            d.sessions.active_session_id.clone(),
            d.sessions.active_revision,
        )
    });

    let bridge_connected = wait.map(|w| w.bridge_connected()).unwrap_or(false);
    super::desktop_state::trace_step("wait snapshot start");
    let mut wait_snapshot = wait
        .map(|w| w.snapshot(active_session_id.as_deref()))
        .unwrap_or(Value::Null);
    super::desktop_state::trace_step("wait snapshot ready");
    crate::platforms::chatgpt_native::overlay_runtime_statuses(store, &mut wait_snapshot);
    if cached_runtime {
        crate::platforms::grok_bot::overlay_cached_runtime_statuses(store, &mut wait_snapshot);
    } else {
        crate::platforms::grok_bot::overlay_runtime_statuses_into_wait_snapshot(store, &mut wait_snapshot);
    }
    crate::session_list::scope_wait_snapshot(&mut wait_snapshot, &hidden_ids);
    if let Some(wait) = wait {
        crate::platforms::antigravity_desktop::project_stop_targets(
            store, wait, active_session_id.as_deref(), &mut wait_snapshot,
        );
    }
    super::desktop_state::trace_step("runtime overlays ready");

    let busy_auto_pending = settings
        .get("busyAuto")
        .and_then(|item| item.get("pending"))
        .cloned();
    let mut state = json!({
        "sessions": sessions,
        "activeSessionId": active_session_id,
        "settings": settings,
        "bridgeConnected": bridge_connected,
        "waitSnapshot": wait_snapshot,
        "rulesStatus": rules_status,
        "accountQuota": crate::quota::cached_json(),
        "activeRevision": active_revision,
        "stoppableSessionIds":crate::platforms::chatgpt_native::public_stoppable_ids(store,wait),
        "sessionRecycleVersions": recycle_versions,
        "sessionClients": crate::client_catalog::session_clients(store),
        "chatgptActiveAccount": chatgpt_accounts.active_json(),
    });
    state["workflowProjectGroups"] = json!(&*store.workflow_groups.read());
    crate::session_list::attach(store, &mut state, current_account.as_deref());
    if let Some(pending) = busy_auto_pending {
        state["busyAutoPending"] = pending;
    }
    if let Some(cwd) = workspace {
        state["bridgeCwd"] = json!(cwd);
    }
    if let Some(port) = wait.and_then(|w| w.bridge_port()) {
        state["bridgePort"] = json!(port);
    }
    if let Some(wait) = wait {
        match wait.port_block() {
            Some(block) => {
                state["bridgePortOwned"] = json!(false);
                let mut holder = json!({ "alive": block.alive });
                if block.port > 0 {
                    holder["port"] = json!(block.port);
                }
                if let Some(pid) = block.pid {
                    holder["pid"] = json!(pid);
                }
                if let Some(profile) = block.profile {
                    holder["profile"] = json!(profile);
                }
                state["bridgePortHolder"] = holder;
            }
            None => {
                state["bridgePortOwned"] = json!(true);
            }
        }
    }
    if let Some(live) = composer_live {
        state["composerLive"] = live.clone();
        crate::platforms::decisions::decorate_status(&mut state, live);
    }
    state
}

/// 「这个 composer 答完了没有」这一个问题所需的状态切片。
///
/// 形状是 [`app_state_json`] 的真子集，`decide::linger_session_success_evidence`
/// 照原样消费；唯一的区别是 `sessions` 里**只有这一个 composer 名下的那条**。
///
/// 为什么值得单开一条路：重试驱动**每个任务一条线程、每半秒问一次**这个问题，
/// `/linger/composer-success` 走的也是它。用全量的话，一批 50 个任务就是每秒上百次
/// 把整库（全部会话 + 全部消息 + settings + 工作区/规则）拼成一棵 Value 再扔掉，
/// 而真正读到的只有一条会话和两张按会话索引的表里的各一项——中间还压着那把
/// 所有界面操作都要抢的 store 锁。
pub fn composer_evidence_state(
    store: &Store,
    wait: Option<&WaitState>,
    composer_id: &str,
) -> Value {
    let sessions: Vec<Value> = if composer_id.trim().is_empty() {
        Vec::new()
    } else {
        store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .filter(|session| {
                    crate::autochat::decide::session_belongs_to_composer(&session.id, composer_id)
                })
                .map(session_state_json)
                .collect()
        })
    };
    json!({
        "sessions": sessions,
        // 取证只读 sessionRuntimeStatuses / sessionQueueCounts，这两张表与活动会话无关；
        // 传 None 顺带省掉 pendingWaits 与 front 那一段。
        "waitSnapshot": wait.map(|w| w.snapshot(None)).unwrap_or(Value::Null),
    })
}

#[tauri::command(async)]
pub fn get_state(
    store: State<Store>,
    wait: State<WaitState>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    let live = bridge.composer_live();
    let mut v = app_state_json(&store, Some(&wait), Some(&live));
    let grok_live = crate::platforms::grok::live();
    if grok_live
        .as_object()
        .map(|m| !m.is_empty())
        .unwrap_or(false)
    {
        v["grokLive"] = grok_live;
    }
    log_cmd(
        "get_state",
        &format!(
            "sessions={} active={:?}",
            v["sessions"].as_array().map(|a| a.len()).unwrap_or(0),
            v["activeSessionId"]
        ),
    );
    Ok(v)
}

/// 侧栏分组用的工作区章，不含消息正文。
///
/// `get_state` 把整库（会话 + 全部消息）推过 IPC，前端深比较还不看 workspace，
/// 章经常到不了分组计算，列表就退化成「未归类」且不画组头。这一份只有
/// `{id, workspace, workspaceSource}`，分组前单独记进内存并写回会话对象。
pub fn list_session_workspaces_json(store: &Store) -> Value {
    store.read(|d| {
        Value::Array(
            d.sessions
                .sessions
                .iter()
                .filter_map(|session| {
                    let workspace = session.workspace.as_deref()?.trim();
                    if workspace.is_empty() {
                        return None;
                    }
                    Some(json!({
                        "id": session.id,
                        "workspace": workspace,
                        "workspaceSource": session.workspace_source,
                    }))
                })
                .collect(),
        )
    })
}

#[tauri::command(async)]
pub fn linger_list_session_workspaces(store: State<Store>) -> Result<Value, String> {
    Ok(list_session_workspaces_json(&store))
}

#[tauri::command(async)]
pub fn get_local_settings(store: State<Store>) -> Result<Value, String> {
    log_cmd("get_local_settings", "");
    serde_json::to_value(store.snapshot().settings).map_err(|e| e.to_string())
}

/// 切换活动会话。
///
/// 侧栏点击会先把活动 id 写进前端内存，聊天不用等整库落盘。这里在 id 真的变了
/// 之后仍推一帧，让别的窗口跟到同一个 id。没变时不落盘、也不推帧。
///
/// 顺带撤掉这条会话在右下角的回复卡片：卡片就是「未读」，用户自己点开了就等于读过。
#[tauri::command(async)]
pub fn set_active_session(
    app: tauri::AppHandle,
    id: Option<String>,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd("set_active_session", &format!("id={id:?}"));
    let changed = store.read(|data| data.sessions.active_session_id != id);
    let revision = if changed {
        let revision = store.op_set_active(id.clone())?;
        request_state_push();
        revision
    } else {
        store.read(|data| data.sessions.active_revision)
    };
    if let Some(id) = id.as_deref() {
        crate::reply_toast::dismiss_session(&app, id);
        // Grok Bot: import the live transcript only when the desktop client is
        // already on this agent. Opening the row does not switch that chat.
        if crate::platforms::grok_bot::is_grok_bot_id(id) {
            let _ = crate::platforms::grok_bot::reconcile_session_from_cdp(&store, id);
        }
        if crate::platforms::is_antigravity_id(id) {
            let _ = crate::platforms::antigravity_desktop::navigate_session(&store, id);
        }
    }
    Ok(json!({ "activeRevision": revision }))
}

#[tauri::command(async)]
pub fn rename_session(id: String, title: String, store: State<Store>) -> Result<Value, String> {
    log_cmd("rename_session", &format!("id={id} title={title}"));
    store.op_rename(&id, title)?;
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn clear_messages(id: String, store: State<Store>) -> Result<Value, String> {
    log_cmd("clear_messages", &format!("id={id}"));
    store.op_clear_messages(&id)?;
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn delete_message(
    session_id: String,
    message_id: String,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd(
        "delete_message",
        &format!("session={session_id} message={message_id}"),
    );
    store.op_delete_message(&session_id, &message_id)?;
    request_state_push();
    Ok(Value::Null)
}

/// 删除会话必须连带撤掉它名下的等待。
///
/// 只删 store 会留下孤儿等待：会话进了回收站，等待还挂在全局队列里——它继续占着
/// 队首把别的会话的 `index` 顶下去（前端于是画出莫名的「等待排队中 #N」）、继续在
/// `sessionRuntimeStatuses` 里报 waitingUser，而对面那个 MCP 调用永远收不到
/// resolve/cancel，就一直挂着。
///
/// `pub(crate)`：手机端删除（`mobile` 模块）走的**必须是同一段**——与 `resolve_and_append`
/// 同一个理由，两处各写一份迟早漂移出「手机删了、等待还挂着」。
/// 返回 (store 里有没有这条, 撤掉的等待数)。
pub(crate) fn delete_session_and_waits(
    store: &Store,
    wait: &WaitState,
    id: &str,
) -> Result<(bool, usize), String> {
    let result = recycle_sessions(store, wait, Some(&[id.to_owned()]), None, false)?;
    result.ensure_unblocked()?;
    Ok((!result.deleted_ids.is_empty(), result.dropped_waits))
}

fn stop_before_recycle(store: &Store, wait: &WaitState, id: &str) -> Result<(), String> {
    // Grok ACP keeps generating after a store-only delete. Stop first so
    // 清空所有 / 清理离线 / 删除所选 actually halt that client's process.
    if crate::platforms::is_grok_id(id) {
        crate::platforms::grok::stop_grok(&crate::platforms::grok::runtime_for_id(id), wait, id)?;
    }
    if let Some(runtime) = crate::platforms::acp_cli::runtime_for_id(id) {
        crate::platforms::acp_cli::stop_session(&runtime, wait, id)?;
    }
    if crate::platforms::is_chatgpt_id(id) {
        if crate::platforms::chatgpt_native::is_silent(store, id) {
            crate::platforms::chatgpt_native::stop(store, wait, id)?;
        } else {
            crate::platforms::chatgpt_desktop::stop(wait, id)?;
        }
    }
    if session_is_antigravity(store, id) {
        crate::platforms::antigravity_desktop::stop_before_recycle(store, wait, id)?;
    }
    Ok(())
}

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecycledSessions {
    pub(crate) deleted_ids: Vec<String>,
    pub(crate) blocked: Vec<crate::session_list::RemovalBlock>,
    pub(crate) dropped_waits: usize,
    pub(crate) recycle_versions: std::collections::BTreeMap<String, u64>,
    pub(crate) cleanup_warning: Option<String>,
}

impl RecycledSessions {
    pub(crate) fn ensure_unblocked(&self) -> Result<(), String> {
        self.blocked.first().map_or(Ok(()), |block| Err(block.message()))
    }
}

pub(crate) fn recycle_sessions(
    store: &Store,
    wait: &WaitState,
    requested: Option<&[String]>,
    mobile: Option<&crate::mobile::MobileState>,
    skip_protected: bool,
) -> Result<RecycledSessions, String> {
    recycle_sessions_with(store, wait, requested, mobile, skip_protected,
        crate::platforms::grok_bot::read_current_account_id, |id| stop_before_recycle(store, wait, id))
}

fn recycle_sessions_with(
    store: &Store,
    wait: &WaitState,
    requested: Option<&[String]>,
    mobile: Option<&crate::mobile::MobileState>,
    skip_protected: bool,
    account: impl Fn() -> Option<String>,
    mut stop: impl FnMut(&str) -> Result<(), String>,
) -> Result<RecycledSessions, String> {
    let (ids, orphans, mut blocked, _reservation, initial_account) = {
        let _boundary = crate::session_list::removal_boundary()?;
        let current = account();
        let mut ids = removable_ids(store, requested, current.as_deref());
        let mut blocked = crate::session_list::removal_blockers(store, &ids, true)?;
        for id in ids.iter().filter(|id| store.session_change_busy(id)) {
            blocked.push(crate::session_list::RemovalBlock::new(id.clone(), "delivery", String::new(), "会话正在投递或回收".into()));
        }
        if !blocked.is_empty() && !skip_protected {
            return Ok(RecycledSessions { blocked, ..Default::default() });
        }
        ids.retain(|id| !blocked.iter().any(|block| block.session_id == *id));
        // A global clear also retires orphaned waits and queue entries from
        // this account. Take the set before stopping any client.
        let mut orphans = Vec::new();
        if requested.is_none() {
            let mut tracked = wait.tracked_session_ids();
            if let Some(phone) = mobile { tracked.extend(phone.outbox_session_ids()); }
            orphans = eligible_orphans(store, tracked, current.as_deref());
        }
        let reserved = ids.iter().chain(&orphans).cloned().collect::<Vec<_>>();
        let reservation = crate::session_list::reserve_removal(store, &reserved)?;
        (ids, orphans, blocked, reservation, current)
    };
    if ids.is_empty() && requested.is_some() {
        return Ok(RecycledSessions { blocked, ..Default::default() });
    }
    // A native actor may need the dispatch lock to finish a write before it
    // consumes Stop. Only the selected conversations remain reserved here.
    for id in &ids { stop(id)?; }
    let (deleted_ids, orphans) = {
        let _boundary = crate::session_list::removal_boundary()?;
        let current = account();
        let mut eligible = removable_ids(store, Some(&ids), current.as_deref());
        if current != initial_account && (eligible.len() != ids.len() || !orphans.is_empty()) {
            return Err("当前 Grok Bot 账号已切换，请刷新会话列表".into());
        }
        let new_blocks = crate::session_list::removal_blockers(store, &eligible, true)?;
        if !new_blocks.is_empty() && !skip_protected {
            blocked.extend(new_blocks);
            return Ok(RecycledSessions { blocked, ..Default::default() });
        }
        eligible.retain(|id| !new_blocks.iter().any(|block| block.session_id == *id));
        blocked.extend(new_blocks);
        let orphans = eligible_orphans(store, orphans, current.as_deref());
        (store.op_recycle_sessions(&eligible)?, orphans)
    };
    let recycle_versions = store.read(|data| deleted_ids.iter().map(|id| {
        (id.clone(), data.sessions.recycle_generation(id))
    }).collect());
    let cleanup_ids = deleted_ids.iter().chain(&orphans).cloned().collect::<Vec<_>>();
    let cleanup_warning = mobile.and_then(|phone| {
        phone.drop_outbox_checked(&cleanup_ids).err().map(|error| {
            eprintln!("[session recycle] queued message cleanup pending: {error}");
            "会话已回收。手机队列文件清理未完成，请稍后重试。".to_owned()
        })
    });
    let mut dropped_waits = 0;
    for id in &cleanup_ids {
        crate::platforms::decisions::cancel_owned(id);
        dropped_waits += wait.clear_session(id, true);
    }
    request_state_push();
    Ok(RecycledSessions { deleted_ids, blocked, dropped_waits, recycle_versions, cleanup_warning })
}

fn removable_ids(store: &Store, requested: Option<&[String]>, account: Option<&str>) -> Vec<String> {
    store.read(|data| {
        let visible = data.sessions.sessions.iter().filter(|row| crate::session_list::visible(row, account));
        match requested {
            Some(requested) => {
                let live: std::collections::BTreeSet<_> = visible.map(|row| row.id.as_str()).collect();
                let mut seen = std::collections::BTreeSet::new();
                requested.iter().filter(|id| live.contains(id.as_str()) && seen.insert(id.as_str())).cloned().collect()
            }
            // Entries are inserted at the head of the recycle bin.
            None => visible.rev().map(|row| row.id.clone()).collect(),
        }
    })
}

fn eligible_orphans(store: &Store, tracked: impl IntoIterator<Item = String>, account: Option<&str>) -> Vec<String> {
    store.read(|data| {
        let live: std::collections::BTreeSet<_> = data.sessions.sessions.iter().map(|row| row.id.as_str()).collect();
        tracked.into_iter().filter(|id| !live.contains(id.as_str()) && data.sessions.previously_visible(id, account)).collect()
    })
}

#[tauri::command(async)]
pub fn delete_session(
    id: String,
    store: State<Store>,
    wait: State<WaitState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    let mobile = app.state::<crate::mobile::MobileState>();
    let result = recycle_sessions(&store, &wait, Some(&[id.clone()]), Some(&mobile), false)?;
    result.ensure_unblocked()?;
    let hit = !result.deleted_ids.is_empty();
    let dropped = result.dropped_waits;
    log_cmd(
        "delete_session",
        &format!("id={id} hit={hit} dropped_waits={dropped}"),
    );
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn clear_all_sessions(store: State<Store>, wait: State<WaitState>, app: tauri::AppHandle) -> Result<Value, String> {
    let mobile = app.state::<crate::mobile::MobileState>();
    let result = recycle_sessions(&store, &wait, None, Some(&mobile), false)?;
    result.ensure_unblocked()?;
    log_cmd("clear_all_sessions", &format!("dropped_waits={}", result.dropped_waits));
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn delete_sessions_batch(
    ids: Vec<String>, skip_protected: Option<bool>, store: State<Store>, wait: State<WaitState>,
    mobile: State<crate::mobile::MobileState>,
) -> Result<Value, String> {
    Ok(json!(recycle_sessions(&store, &wait, Some(&ids), Some(&mobile), skip_protected.unwrap_or(false))?))
}

#[tauri::command(async)]
pub fn toggle_pin_session(id: String, store: State<Store>) -> Result<Value, String> {
    log_cmd("toggle_pin_session", &format!("id={id}"));
    store.op_toggle_pin(&id)?;
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn reorder_sessions(ids: Vec<String>, store: State<Store>) -> Result<Value, String> {
    log_cmd("reorder_sessions", &format!("n={}", ids.len()));
    store.op_reorder(&ids)?;
    request_state_push();
    Ok(Value::Null)
}

/// resolve 当前 session 的 front wait，命中后把用户回复落到本地会话。
///
/// **返回值必须是 bool**：前端 `useChatManager` 用
/// `if (await submitReply(...)) { 清草稿 } else { toast("发送失败：当前没有可匹配的等待") }`
/// 判定成败。返回 `null` 会被 JS 当成 falsy，于是每一次成功发送都会弹这条错误
/// 并把草稿留在输入框里。
///
/// 未命中 wait 时**不落盘消息**：此时前端保留草稿等用户重试，若这里已经追加过
/// 一条 user 消息，重试就会在会话里留下重复内容。
///
/// `pub(crate)`：手机端回复（`mobile` 模块）走的**必须是同一段**——桌面与手机
/// 各写一份的话，两处迟早漂移出「手机发了桌面没记」这类账对不上的 bug。
pub(crate) fn resolve_and_append(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    resolve_and_append_for_target(store, wait, session_id, text, images, None)
}

pub(crate) fn resolve_and_append_for_target(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    expected: Option<&crate::wait::ReplyTarget>,
) -> Result<Value, String> {
    crate::session_autonomy_runtime::guard_send(session_id,crate::busy_auto::stamp_wanted())?;
    crate::workflows::runtime::guard_send(session_id)?;
    // 投递前的最后一道闸。落盘那一关（`bridge::persist_wait_request_to_store`）已经拦过
    // 一次，这里兜的是「先入队、后盖章」之间那半拍溜过去的：宁可让用户看见一条错误，
    // 也不能把回复静默投进另一个项目的对话。
    //
    // composer UUID 例外：身份晚到时等待先按进程 cwd 入队，认出真身后会话会被
    // restamp 到 Cursor 库里的仓库，但 WaitEntry.workspace 仍是旧 cwd。两边不一致
    // 是收编留下的陈旧元数据，不是串台。再拒就会出现「等待条亮着、点发送失败」。
    if let (Some(stamped), Some(incoming)) = (
        store.session_workspace(session_id),
        expected.and_then(|target| target.workspace.clone()).or_else(|| wait.front_workspace(session_id)),
    ) {
        if !super::same_workspace(&stamped, &incoming) {
            // 权威章（含 leftover 纠正过的 mcp 号）对进程级 cwd：不是串台。
            // composer UUID 仍单独放行：身份晚到时 WaitEntry.workspace 可能还是旧 cwd。
            if store.session_workspace_is_authoritative(session_id)
                || crate::cursor_identity::looks_like_composer_id(session_id)
            {
                eprintln!(
                    "[wait] submit workspace stale session={session_id} stamped={stamped} wait={incoming}; delivering"
                );
            } else {
                return Err(format!(
                    "该会话属于 {stamped}，而这条等待来自 {incoming}；已拒绝投递，以免回复串到另一个项目"
                ));
            }
        }
    }
    // 气泡渲染的是 `Message.body`：图必须编进 body 才看得见。Cursor 的模型通道仍拿原始
    // text + images（MCP 侧按 image 块回传）。Grok 把 image 块收成 base64 文本，认不出图，
    // 所以改成交一个附件文件，正文里只留 `[Image #n: path]`。
    let body = crate::wait::markdown_body_with_images(&text, &images);
    let title_from = text.clone();
    let platform = session_platform(store, session_id);
    let grok_turn = crate::platforms::is_grok_id(session_id) || platform.as_deref() == Some("grok");
    let attach_images = grok_turn
        || crate::platforms::acp_cli::spec_for_session(session_id, platform.as_deref()).is_some()
        || crate::platforms::is_chatgpt_id(session_id)
        || platform.as_deref() == Some(crate::platforms::CHATGPT_PLATFORM)
        || crate::platforms::is_antigravity_id(session_id)
        || platform.as_deref() == Some(crate::platforms::ANTIGRAVITY_PLATFORM);
    let (model_text, model_images) = if attach_images {
        if let Some(note) = crate::platforms::grok::materialize_tool_images(
            store.session_workspace(session_id).as_deref(),
            &text,
            &images,
        ) {
            (note, Vec::new())
        } else if images.is_empty() {
            (text, images)
        } else if !grok_turn {
            return Err("图片没有写成附件，这一轮没有发出".into());
        } else {
            (body.clone(), images)
        }
    } else {
        (text, images)
    };
    // An MCP reply continues the current Cursor user bubble. Remember its
    // identity before releasing the wait so a later manual turn cannot be stopped.
    let cursor_wait_origin = (crate::cursor_identity::looks_like_composer_id(session_id)
        && crate::workflows::runtime::outgoing_stamp().is_some()).then(|| {
        use crate::mirror::store::SqliteBubbles;
        SqliteBubbles::default_path().and_then(|p| SqliteBubbles::new(p).latest_exchange(session_id).ok())
            .map(|turn| turn.user_key).unwrap_or_default()
    });
    let resolved = if let Some(target) = expected {
        if target.confirms {
            wait.resolve_request_confirmed(session_id, target, model_text, model_images)?
        } else {
            wait.resolve_front_for_request(session_id, Some(target), model_text, model_images)
        }
    } else if session_is_chatgpt(store, session_id) {
        crate::platforms::chatgpt_lifecycle::guard_send(store, wait, session_id)?;
        match wait.resolve_front_confirmed(session_id, model_text, model_images) {
            Ok(resolved) => resolved,
            Err(error) => { request_state_push(); return Err(error); }
        }
    } else {
        wait.resolve_front(session_id, model_text, model_images)
    };
    if resolved.is_none() {
        request_state_push();
        return Ok(Value::Bool(false));
    }
    let Some(_) =
        store.op_append_message_with(session_id, "user".into(), body, true, |session| {
            if let (Some(origin), Some(last)) = (cursor_wait_origin, session.messages.last_mut()) {
                last.extra.insert("workflowCursorWait".into(), Value::String(origin));
            }
            if crate::busy_auto::stamp_wanted() {
                session.extra.insert("sessionFixedReplyUsed".into(), Value::Bool(true));
                if let Some(message) = session.messages.last_mut() {
                    message.extra.insert("busyAuto".into(), Value::Bool(true));
                }
            }
        })
            .map_err(|error| format!("[delivery_unknown] 提问已交付，但本地消息保存失败：{error}"))?
    else {
        return Err(format!("[delivery_unknown] 提问已交付，但本地会话已不存在：{session_id}"));
    };
    let _ = store.op_title_opening_from_send(session_id, &title_from);
    // resolve 把 wait 从队列摘掉了，推一帧让等待条与倒计时立刻消失。
    request_state_push();
    Ok(Value::Bool(true))
}

/// 有 wait 走 [`resolve_and_append`]；离线 UUID 会话走 Cursor `composer.submit`。
///
/// 回复中 / 老 `mcp-*` 返 `false`（调用方入队）。对面还在生成则 stash 正文、
/// 点亮后返 `true`（清草稿），等轮询说停再 kick。问不到死活、没窗口、
/// 图解码/唤起失败 → `Err`。
///
/// Grok（`grok-` 或 `platform=grok` 的 mcp 号）同样：有没挂起的等待就投进等待。
/// `session/prompt` 还堵在 `wait_for_user_input` 里时也投，这一句就是那轮的出口。
/// 没有可投递的等待、仍在生成或文件刚还在写，则返 `false`，桌面待发队列和手机
/// outbox 都认这个值。不在这里写气泡，也不另开一轮。
pub(crate) fn resolve_or_resume_and_append(
    store: &Store,
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    resolve_or_resume_with_delivery(store, wait, bridge, session_id, text, images, None)
}

fn resolve_or_resume_with_delivery(
    store: &Store, wait: &WaitState, bridge: &LingerBridge, session_id: &str,
    text: String, images: Vec<Value>, delivery: Option<&str>,
) -> Result<Value, String> {
    if wait.has_structured_decision(session_id){return Err("当前来源只有一个回复通道，请先处理决策；普通消息尚未发送".into());}
    if store.read(|d|d.sessions.sessions.iter().any(|s|s.id==session_id&&s.extra.get("teamDecisionOnly")==Some(&json!(true)))){return Err("请在团队决策卡中回答，或打开团队面板查看任务".into());}
    crate::workflows::runtime::guard_send(session_id)?;
    if crate::platforms::is_grok_bot_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::GROK_BOT_PLATFORM)
    {
        return crate::platforms::grok_bot::submit_with_delivery(store, session_id, text, images, delivery);
    }
    let grok_cli = crate::platforms::is_grok_id(session_id)
        || session_platform(store, session_id).as_deref() == Some("grok");
    if grok_cli {
        // 重连窗口里的等待通道已经没了。写进聊天的话模型收不到，桌面队列也空着。
        if wait.only_parked_waits(session_id) {
            eprintln!("[grok] reply held for composer queue session={session_id} reason=parked");
            return Ok(Value::Bool(false));
        }
        // 没挂起的等待已经在队列里：这一句就是当前 `wait_for_user_input` 的回复。
        // `session/prompt` 还没返回时 `is_generating` 仍为真，不能因此改去排队，
        // 否则这一轮要等回复才结束，回复又因为「还在生成」投不进去。
        if !wait.pending_request_ids(session_id).is_empty() {
            return resolve_and_append(store, wait, session_id, text, images);
        }
        // 没有可投递的等待，而这一轮仍标着回复中，或文件刚还在写。
        // 这时写进聊天的话，模型还在上一轮里，桌面队列也是空的。
        if crate::platforms::grok::runtime_for_id(session_id).is_generating(session_id)
            || grok_send_waits_for_queue(wait, session_id)
        {
            eprintln!("[grok] reply held for composer queue session={session_id}");
            return Ok(Value::Bool(false));
        }
    }
    if crate::platforms::is_grok_id(session_id) {
        return crate::platforms::grok::submit(
            &crate::platforms::grok::runtime_for_session(store, session_id)?,
            store,
            wait,
            session_id,
            text,
            images,
        );
    }
    if crate::platforms::is_chatgpt_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::CHATGPT_PLATFORM)
    {
        return deliver_chatgpt_reply(
            store,
            wait,
            session_id,
            text,
            images,
            crate::platforms::chatgpt_desktop::SendOrigin::Desktop,
        );
    }
    if crate::platforms::is_antigravity_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::ANTIGRAVITY_PLATFORM)
    {
        return crate::platforms::antigravity_desktop::submit(store, wait, session_id, text, images);
    }
    if let Some(spec) = session_acp_spec(store, session_id) {
        return deliver_acp_reply(spec, store, wait, session_id, text, images);
    }
    // Grok CLI 铸出来的 mcp 号。不能收编成新的 grok- ACP 会话。
    // 没挂等待、也没在回复，才把这句打进当前工作区上已经开着的那只 Grok 终端。
    if session_platform(store, session_id).as_deref() == Some("grok") {
        return deliver_grok_terminal_reply(store, wait, session_id, text, images);
    }
    let cursor_account = crate::client_accounts::cursor::session_profile(store, session_id)?;
    if let Some(account) = &cursor_account {
        let composer = composer_id_of_session(session_id)?;
        crate::client_accounts::cursor::verify_session(bridge, &composer, account)?;
    }
    resolve_or_resume_with(
        store,
        wait,
        session_id,
        text,
        images,
        |composer_id| crate::autochat::probe_running(bridge, composer_id),
        |composer_id, text, images| crate::autochat::session_resume::kick_submit_bound(bridge, composer_id, text, images, cursor_account.as_ref()),
    )
}

/// Phone reply. Grok Bot goes through `submit_silent` so the desktop chat stays
/// where it is. Other engines keep the desktop send path.
pub(crate) fn resolve_phone_reply(
    store: &Store,
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    resolve_phone_reply_with_delivery(store,wait,bridge,session_id,text,images,None)
}

pub(crate) fn resolve_phone_reply_with_delivery(
    store:&Store,wait:&WaitState,bridge:&LingerBridge,session_id:&str,text:String,images:Vec<Value>,delivery_id:Option<&str>,
) -> Result<Value,String>{
    if wait.has_structured_decision(session_id){return Err("当前来源只有一个回复通道，请先处理决策；普通消息尚未发送".into());}
    if store.read(|d|d.sessions.sessions.iter().any(|s|s.id==session_id&&s.extra.get("teamDecisionOnly")==Some(&json!(true)))){return Err("请在团队决策卡中回答，或打开团队面板查看任务".into());}
    if crate::platforms::is_grok_bot_id(session_id)
        || session_platform(store, session_id).as_deref()
            == Some(crate::platforms::GROK_BOT_PLATFORM)
    {
        return crate::platforms::grok_bot::submit_silent(store, session_id, text, images, delivery_id);
    }
    if crate::platforms::is_chatgpt_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::CHATGPT_PLATFORM)
    {
        return resolve_chatgpt_reply_with_delivery(
            store,
            wait,
            session_id,
            text,
            images,
            crate::platforms::chatgpt_desktop::SendOrigin::Phone,
            delivery_id,
        );
    }
    if crate::platforms::is_antigravity_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::ANTIGRAVITY_PLATFORM)
    {
        return crate::platforms::antigravity_desktop::submit_with_delivery(store, wait, session_id, text, images, delivery_id);
    }
    resolve_or_resume_and_append(store, wait, bridge, session_id, text, images)
}

fn deliver_chatgpt_reply(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    origin: crate::platforms::chatgpt_desktop::SendOrigin,
) -> Result<Value, String> {
    resolve_chatgpt_reply_with_delivery(store,wait,session_id,text,images,origin,None)
}

pub(crate) fn resolve_chatgpt_reply_with_delivery(
    store:&Store,wait:&WaitState,session_id:&str,text:String,images:Vec<Value>,
    origin:crate::platforms::chatgpt_desktop::SendOrigin,delivery_id:Option<&str>,
) -> Result<Value,String>{
    crate::session_autonomy_runtime::guard_send(session_id,crate::busy_auto::stamp_wanted() || delivery_id.is_some_and(|id|id.starts_with("auto-")||id.starts_with("auto:")))?;
    if crate::platforms::chatgpt_native::is_silent(store, session_id) {
        return crate::platforms::chatgpt_native::submit_with_delivery(store,wait,session_id,text,images,delivery_id);
    }
    crate::workflows::runtime::guard_send(session_id)?;
    let fingerprint_text = text.clone();
    let fingerprint_images = images.clone();
    crate::platforms::chatgpt_delivery::once(store, session_id, delivery_id, &fingerprint_text, &fingerprint_images, || {
        crate::platforms::chatgpt_lifecycle::guard_send(store, wait, session_id)?;
        deliver_chatgpt_desktop_reply(store, wait, session_id, text, images, origin)
    })
}

fn deliver_chatgpt_desktop_reply(
    store: &Store, wait: &WaitState, session_id: &str, text: String, images: Vec<Value>,
    origin: crate::platforms::chatgpt_desktop::SendOrigin,
) -> Result<Value, String> {
    crate::platforms::chatgpt_ingress::reconcile_before_reply(store, wait, session_id)?;
    crate::platforms::chatgpt_wait_turn::retire_finished_waits_on_send(store, wait, session_id);
    if wait.only_parked_waits(session_id) {
        eprintln!("[chatgpt] reply held for composer queue session={session_id} reason=parked");
        return Ok(Value::Bool(false));
    }
    if !wait.pending_request_ids(session_id).is_empty() {
        // Confirmed MCP replies carry materialized image attachments too.
        // Only model changes require stopping the old desktop turn.
        if crate::platforms::chatgpt_desktop::has_pending_model_options(store, session_id) {
            return crate::platforms::chatgpt_desktop::submit(store, wait, session_id, text, images, origin);
        }
        let resolved = resolve_and_append(store, wait, session_id, text.clone(), images.clone())?;
        if resolved == Value::Bool(true) { return Ok(resolved); }
        // A closed channel definitively rejected this input. It has not been
        // persisted, so the same submission can safely take the native path.
    }
    if crate::platforms::chatgpt_desktop::is_generating(session_id)
        || grok_send_waits_for_queue(wait, session_id)
    {
        eprintln!("[chatgpt] reply held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    crate::platforms::chatgpt_desktop::submit(store, wait, session_id, text, images, origin)
}

fn deliver_acp_reply(
    spec: &'static crate::platforms::acp_cli::AcpEngineSpec,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    let engine = spec.engine;
    if wait.only_parked_waits(session_id) {
        eprintln!("[{engine}] reply held for composer queue session={session_id} reason=parked");
        return Ok(Value::Bool(false));
    }
    if !wait.pending_request_ids(session_id).is_empty() {
        return resolve_and_append(store, wait, session_id, text, images);
    }
    let runtime = crate::platforms::acp_cli::runtime_for_session(spec, store, session_id)?;
    if runtime.is_generating(session_id) || grok_send_waits_for_queue(wait, session_id) {
        eprintln!("[{engine}] reply held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    crate::platforms::acp_cli::submit(&runtime, store, wait, session_id, text, images)
}

fn resolve_or_resume_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    probe: impl Fn(&str) -> Result<Option<bool>, String>,
    kick: impl Fn(&str, &str, &[Value]) -> Result<Value, String>,
) -> Result<Value, String> {
    crate::platforms::reject_unwired_grok(session_id)?;
    let started = std::time::Instant::now();
    let has_wait = !wait.pending_request_ids(session_id).is_empty();
    let (branch, result) = if has_wait {
        (
            "resolve",
            resolve_and_append(store, wait, session_id, text, images),
        )
    } else if wait.is_replying(session_id) {
        ("replying", Ok(Value::Bool(false)))
    } else if !crate::cursor_identity::looks_like_composer_id(session_id) {
        ("false", Ok(Value::Bool(false)))
    } else {
        let composer_id = wait
            .composer_id_for_session(session_id)
            .unwrap_or_else(|| session_id.to_string());
        match probe(&composer_id) {
            Ok(Some(true)) if crate::session_autonomy_runtime::InternalGuard::active() => {
                ("managed-replying", Ok(Value::Bool(false)))
            }
            Ok(Some(true)) => {
                wait.stash_resume(session_id, &composer_id, text, images);
                wait.start_replying_from_user(session_id, &composer_id);
                request_state_push();
                ("probe-stash", Ok(Value::Bool(true)))
            }
            Ok(Some(false)) => {
                wait.start_replying_from_user(session_id, &composer_id);
                (
                    "kick",
                    persist_after_kick(store, wait, session_id, &composer_id, &text, &images, kick),
                )
            }
            Ok(None) => (
                "probe-unknown",
                Err("问不到 Cursor 是否在跑，稍后再试".into()),
            ),
            Err(error) => ("probe-err", Err(error)),
        }
    };
    let ok = match &result {
        Ok(Value::Bool(true)) => "true",
        Ok(_) => "false",
        Err(_) => "err",
    };
    eprintln!(
        "[submit] session={session_id} has_wait={has_wait} branch={branch} ok={ok} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    result
}

fn persist_after_kick(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    composer_id: &str,
    text: &str,
    images: &[Value],
    kick: impl Fn(&str, &str, &[Value]) -> Result<Value, String>,
) -> Result<Value, String> {
    if let Err(error) = kick(composer_id, text, images) {
        wait.end_replying(session_id);
        return Err(error);
    }
    let body = crate::wait::markdown_body_with_images(text, images);
    let persisted=store.op_append_message(session_id,"user".into(),body,true);
    if crate::session_autonomy_runtime::InternalGuard::active() && !matches!(&persisted,Ok(true)) {
        wait.end_replying(session_id);
        return Err("[delivery_unknown] Cursor 已接收启动请求，本地消息保存未确认".into());
    }
    if !persisted? {
        wait.end_replying(session_id);
        return Err(format!("session not found: {session_id}"));
    }
    let _ = store.op_title_opening_from_send(session_id, text);
    request_state_push();
    Ok(Value::Bool(true))
}

/// 轮询发现对面停了：把 stash 踢出去，成功才落盘。
pub(crate) fn flush_stashed_resume(
    store: &Store,
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
) -> Result<bool, String> {
    let cursor_account = crate::client_accounts::cursor::session_profile(store, session_id)?;
    flush_stashed_resume_with(store, wait, session_id, |composer_id, text, images| {
        crate::autochat::session_resume::kick_submit_bound(bridge, composer_id, text, images, cursor_account.as_ref())
    })
}

fn flush_stashed_resume_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    kick: impl Fn(&str, &str, &[Value]) -> Result<Value, String>,
) -> Result<bool, String> {
    let Some(stash) = wait.take_resume(session_id) else {
        return Ok(false);
    };
    match persist_after_kick(
        store,
        wait,
        session_id,
        &stash.composer_id,
        &stash.text,
        &stash.images,
        kick,
    ) {
        Ok(_) => Ok(true),
        Err(error) => {
            eprintln!("[resume] stash kick failed session={session_id} {error}");
            Err(error)
        }
    }
}

/// wait 已入队：stash 当作用户回复投进去，不要再 composer.submit。
/// 离线时已经落过用户气泡的，这里只唤醒等待，不再写第二条。
pub(crate) fn deliver_stashed_resume_to_wait(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
) -> bool {
    let Some(stash) = wait.take_resume(session_id) else {
        return false;
    };
    let body = crate::wait::markdown_body_with_images(&stash.text, &stash.images);
    let already = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.messages.last())
            .is_some_and(|message| message.role == "user" && message.body == body)
    });
    if already {
        let delivered = wait
            .resolve_front(session_id, stash.text, stash.images)
            .is_some();
        if delivered {
            request_state_push();
            eprintln!("[resume] stash delivered into wait session={session_id} (bubble kept)");
        } else {
            eprintln!("[resume] stash missed wait session={session_id}");
        }
        return delivered;
    }
    match resolve_and_append(store, wait, session_id, stash.text, stash.images) {
        Ok(Value::Bool(true)) => {
            eprintln!("[resume] stash delivered into wait session={session_id}");
            true
        }
        Ok(_) => {
            eprintln!("[resume] stash missed wait session={session_id}");
            false
        }
        Err(error) => {
            eprintln!("[resume] stash deliver failed session={session_id} {error}");
            false
        }
    }
}

/// 这一轮还没结束、而且没有可投递的等待：调用方应把正文留在待发队列。
fn grok_send_waits_for_queue(wait: &WaitState, session_id: &str) -> bool {
    wait.grok_send_should_queue(session_id)
}

fn session_platform(store: &Store, session_id: &str) -> Option<String> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| {
                session
                    .extra
                    .get("platform")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
    })
}

/// 没挂等待的 Grok CLI：打进工作区上唯一的那只终端。打不进去就不写气泡。
fn deliver_grok_terminal_reply(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    let workspace = store
        .session_workspace(session_id)
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    let spoken = if images.is_empty() {
        text.clone()
    } else {
        crate::platforms::grok::materialize_tool_images(Some(workspace.as_str()), &text, &images)
            .ok_or_else(|| "图片没有写成附件，没有送进 Grok 终端".to_string())?
    };
    if spoken.trim().is_empty() {
        return Err("没有可发送的内容".into());
    }
    let pid = crate::platforms::grok_terminal::terminal_pid_for_workspace(&workspace)?;
    crate::platforms::grok_terminal::inject_prompt(pid, &spoken)?;
    let body = crate::wait::markdown_body_with_images(&text, &images);
    if !store.op_append_message(session_id, "user".into(), body, true)? {
        return Err(format!("session not found: {session_id}"));
    }
    let _ = store.op_title_opening_from_send(session_id, &text);
    wait.start_replying_from_user(session_id, session_id);
    request_state_push();
    eprintln!("[grok] terminal prompt injected session={session_id} pid={pid}");
    Ok(Value::Bool(true))
}

/// 离线的 Grok CLI 会话：气泡留在原 id 上，正文等下一次 wait 接回再投出。
fn queue_offline_grok_cli_reply(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    let body = crate::wait::markdown_body_with_images(&text, &images);
    if !store.op_append_message(session_id, "user".into(), body, true)? {
        return Err(format!("session not found: {session_id}"));
    }
    let _ = store.op_title_opening_from_send(session_id, &text);
    wait.stash_resume(session_id, session_id, text, images);
    request_state_push();
    eprintln!("[grok] offline reply queued session={session_id}");
    Ok(Value::Bool(true))
}

/// 会话已经建好后再写模式和模型。失败不撤销会话，调用方看 `modeError` / `modelError`。
/// 与手机 `POST /api/grok/create` 同一套：空模式、空模型表示沿用 Grok 自己的默认。
pub(crate) fn apply_grok_create_prefs(
    store: &Store,
    result: &mut Value,
    mode: Option<&str>,
    model: &str,
    effort: &str,
) {
    let session_id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if session_id.is_empty() {
        return;
    }
    if let Some(mode) = mode.map(str::trim).filter(|mode| !mode.is_empty()) {
        match set_grok_session_mode(store, &session_id, mode) {
            Ok(applied) => {
                result["mode"] = applied.get("mode").cloned().unwrap_or_else(|| json!(mode));
            }
            Err(error) => {
                result["modeError"] = json!(error);
            }
        }
    }
    if model.trim().is_empty() {
        return;
    }
    match set_grok_session_model(store, &session_id, model.trim(), effort.trim()) {
        Ok(applied) => {
            result["model"] = applied
                .get("model")
                .cloned()
                .unwrap_or_else(|| json!(model.trim()));
            result["effort"] = applied
                .get("effort")
                .cloned()
                .unwrap_or_else(|| json!(effort.trim()));
        }
        Err(error) => {
            result["modelError"] = json!(error);
        }
    }
}

/// Phase 2：优先 resolve 当前 session 的 front wait，再把用户回复落到本地会话。
///
/// `mode` / `model` / `effort` 由桌面新建弹框传入。空值沿用 Grok 自己的默认。
#[tauri::command(async)]
pub fn linger_create_grok_session(
    cwd: Option<String>,
    workspace: Option<String>,
    mode: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    store: State<Store>,
    wait: State<WaitState>,
) -> Result<Value, String> {
    let cwd = cwd
        .or(workspace)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    log_cmd(
        "linger_create_grok_session",
        &format!(
            "cwd={cwd} mode={} model={}",
            mode.as_deref().unwrap_or(""),
            model.as_deref().unwrap_or("")
        ),
    );
    let mut created = open_grok_cli_session(&store, &wait, &cwd, model.as_deref().unwrap_or(""))?;
    apply_grok_create_prefs(
        &store,
        &mut created,
        mode.as_deref(),
        model.as_deref().unwrap_or(""),
        effort.as_deref().unwrap_or(""),
    );
    Ok(created)
}

/// 桌面和手机新建 ACP CLI 会话（Claude 等）。`engine` 必须是登记过的 ACP 引擎。
#[tauri::command(async)]
pub fn linger_create_acp_session(
    engine: Option<String>,
    cwd: Option<String>,
    workspace: Option<String>,
    mode: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    model_params: Option<Value>,
    store: State<Store>,
    wait: State<WaitState>,
) -> Result<Value, String> {
    let engine = engine.unwrap_or_default();
    let Some(spec) = crate::platforms::acp_cli::spec_for_engine(&engine) else {
        return Err(format!("这个创建命令不认识客户端「{}」", engine.trim()));
    };
    let cwd = cwd
        .or(workspace)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    log_cmd(
        "linger_create_acp_session",
        &format!("engine={} cwd={cwd}", spec.engine),
    );
    let mut created = open_acp_session(
        spec,
        &store,
        &wait,
        &cwd,
        mode.as_deref(),
        model.as_deref(),
        effort.as_deref(),
    )?;
    if let Some(params) = model_params.as_ref().filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty())) {
        let id = created["sessionId"].as_str().unwrap_or("").to_owned();
        if created.get("modelError").is_none() {
            if let Err(error) = apply_owned_session_params(&store, &id, params) { created["modelError"] = json!(error); }
        }
    }
    Ok(created)
}

#[tauri::command(async)]
pub fn linger_acp_compose_models(engine: Option<String>, store: State<'_, Store>) -> Result<Value, String> {
    log_cmd("linger_acp_compose_models", engine.as_deref().unwrap_or(""));
    let spec = match engine.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(engine) => crate::platforms::acp_cli::spec_for_engine(engine)
            .ok_or_else(|| format!("不认识客户端「{engine}」"))?,
        None => &crate::platforms::acp_cli::CLAUDE_SPEC,
    };
    Ok(crate::platforms::acp_cli::compose_models(spec, &store))
}

pub(crate) fn open_claude_session(
    store: &Store,
    wait: &WaitState,
    cwd: &str,
    mode: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value, String> {
    open_acp_session(
        &crate::platforms::acp_cli::CLAUDE_SPEC,
        store,
        wait,
        cwd,
        mode,
        model,
        effort,
    )
}

pub(crate) fn open_acp_session(
    spec: &'static crate::platforms::acp_cli::AcpEngineSpec,
    store: &Store,
    wait: &WaitState,
    cwd: &str,
    mode: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value, String> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err("缺少工作区路径".into());
    }
    let runtime = crate::platforms::acp_cli::runtime_for_creation(spec, store, cwd, model.unwrap_or("").trim())?;
    runtime.attach_wait(wait);
    let linger_id = runtime.create_session(cwd).map_err(|error| {
        format!("{} 未能新建会话：{error}", spec.label)
    })?;
    let acp = linger_id
        .strip_prefix(spec.prefix)
        .unwrap_or(linger_id.as_str());
    crate::platforms::acp_cli::seed_session(
        store,
        &runtime,
        &linger_id,
        cwd,
        acp,
    )?;
    let mut created = json!({ "ok": true, "sessionId": linger_id, "engine": spec.engine });
    apply_claude_create_prefs(
        store,
        &mut created,
        mode,
        model.unwrap_or(""),
        effort.unwrap_or(""),
    );
    request_state_push();
    Ok(created)
}

fn apply_claude_create_prefs(
    store: &Store,
    result: &mut Value,
    mode: Option<&str>,
    model: &str,
    effort: &str,
) {
    let session_id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if session_id.is_empty() {
        return;
    }
    if let Some(mode) = mode.map(str::trim).filter(|mode| !mode.is_empty()) {
        match set_owned_session_mode(store, &session_id, mode) {
            Ok(applied) => {
                result["mode"] = applied
                    .get("preferredMode")
                    .cloned()
                    .unwrap_or_else(|| json!(mode));
            }
            Err(error) => {
                result["modeError"] = json!(error);
            }
        }
    }
    if model.trim().is_empty() {
        return;
    }
    match set_owned_session_model(store, &session_id, model.trim(), effort.trim()) {
        Ok(applied) => {
            result["model"] = applied
                .get("model")
                .cloned()
                .unwrap_or_else(|| json!(model.trim()));
            result["effort"] = applied
                .get("effort")
                .cloned()
                .unwrap_or_else(|| json!(effort.trim()));
        }
        Err(error) => {
            result["modelError"] = json!(error);
        }
    }
}

#[tauri::command(async)]
pub fn linger_create_chatgpt_desktop_session(
    cwd: Option<String>,
    workspace: Option<String>,
    transport: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    model_params: Option<Value>,
    store: State<Store>,
) -> Result<Value, String> {
    let cwd = cwd
        .or(workspace)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    log_cmd("linger_create_chatgpt_desktop_session", &format!("cwd={cwd}"));
    match crate::platforms::chatgpt_native::transport(transport.as_deref())? {
        "silent" => crate::platforms::chatgpt_native::create_session(&store, &cwd, model.as_deref().unwrap_or(""), effort.as_deref().unwrap_or(""), model_params.as_ref()),
        _ => {
            let mut created = crate::platforms::chatgpt_desktop::create_session_with_options(&store, &cwd, model.as_deref().unwrap_or(""), effort.as_deref().unwrap_or(""), model_params.as_ref())?;
            created["transport"] = json!("desktop");
            Ok(created)
        }
    }
}

/// Creation capabilities must come from the selected client/transport.
#[tauri::command(async)]
pub fn linger_compose_catalog(
    store: State<'_, Store>,
    engine: String,
    transport: Option<String>,
    cached_scope: Option<String>,
) -> Result<Value, String> {
    match engine.as_str() {
        "chatgpt" => {
            let transport = crate::platforms::chatgpt_native::transport(transport.as_deref())?;
            if let Some(scope) = cached_scope.as_deref() {
                let quota = crate::quota::cached_json();
                let current = crate::platforms::chatgpt_native::compose_catalog_scopes(&store, &quota["chatgpt"]);
                if current[transport].as_str() == Some(scope) {
                    return Ok(json!({"ok":true,"catalogScope":scope,"unchanged":true}));
                }
            }
            let catalog = crate::platforms::chatgpt_native::compose_models_for_transport(&store, transport)?;
            if cached_scope.is_some() && catalog["cached"] == true {
                return Err(catalog["catalogError"].as_str().unwrap_or("模型清单读取失败").into());
            }
            Ok(catalog)
        }
        "claude" | "kiro" | "kiro-ide" => Ok(crate::platforms::acp_cli::compose_models(
            crate::platforms::acp_cli::spec_for_engine(&engine).ok_or("不支持此客户端")?, &store,
        )),
        "antigravity" => crate::platforms::antigravity_desktop::models_for_account(&store, None),
        "grok" => Ok(grok_compose_models()),
        _ => Err("不支持此客户端的创建设置".into()),
    }
}

#[tauri::command(async)]
pub fn linger_list_chatgpt_desktop_threads() -> Result<Value, String> {
    log_cmd("linger_list_chatgpt_desktop_threads", "");
    let threads = crate::platforms::chatgpt_desktop::list_threads()?;
    Ok(json!({
        "ok": true,
        "engine": "chatgpt",
        "threads": threads
            .into_iter()
            .map(|thread| json!({
                "id": thread.id,
                "title": thread.title,
                "cwd": thread.cwd
            }))
            .collect::<Vec<_>>()
    }))
}

#[tauri::command(async)]
pub fn linger_create_antigravity_session(
    cwd: Option<String>,
    workspace: Option<String>,
    model: Option<String>,
    store: State<Store>,
) -> Result<Value, String> {
    let cwd = cwd
        .or(workspace)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    log_cmd("linger_create_antigravity_session", &format!("cwd={cwd}"));
    crate::platforms::antigravity_desktop::create_session(&store, &cwd, model.as_deref())
}

#[tauri::command(async)]
pub fn linger_list_antigravity_summaries() -> Result<Value, String> {
    log_cmd("linger_list_antigravity_summaries", "");
    let summaries = crate::platforms::antigravity_desktop::list_summaries()?;
    Ok(json!({
        "ok": true,
        "engine": "antigravity",
        "summaries": summaries
            .into_iter()
            .map(|s| json!({
                "conversationId": s.conversation_id,
                "title": s.title,
                "workspace": s.workspace,
                "status": s.status,
                "lastModifiedTime": s.last_modified_time,
                "notFullyIdle": s.not_fully_idle,
            }))
            .collect::<Vec<_>>()
    }))
}

#[tauri::command(async)]
pub fn linger_sync_antigravity_sessions(store: State<Store>) -> Result<Value, String> {
    log_cmd("linger_sync_antigravity_sessions", "");
    let count = crate::platforms::antigravity_desktop::sync_sessions_to_store(&store)?;
    Ok(json!({ "ok": true, "engine": "antigravity", "synced": count }))
}

#[tauri::command(async)]
pub fn linger_get_antigravity_status() -> Result<Value, String> {
    log_cmd("linger_get_antigravity_status", "");
    crate::platforms::antigravity_desktop::read_account_quota()
}


/// 新建 Grok 会话时还没有会话号。清单与手机 `GET /api/grok/models` 同一份。
#[tauri::command(async)]
pub fn linger_grok_compose_models(store: State<'_, Store>) -> Result<Value, String> {
    log_cmd("linger_grok_compose_models", "");
    Ok(grok_compose_models_for_accounts(&store))
}

/// 桌面 `linger_create_grok_session` 和手机 `POST /api/grok/create` 共用。
/// `cwd` 必须是非空项目目录：Grok CLI 的 `session/new` 不接受没有工作区的会话。
pub(crate) fn open_grok_cli_session(
    store: &Store,
    wait: &WaitState,
    cwd: &str,
    model: &str,
) -> Result<Value, String> {
    open_grok_session_inner(store, wait, cwd, model, false)
}

pub(crate) fn open_grok_cli_handoff_session(
    store: &Store,
    wait: &WaitState,
    cwd: &str,
    model: &str,
) -> Result<Value, String> {
    open_grok_session_inner(store, wait, cwd, model, true)
}

fn open_grok_session_inner(
    store: &Store,
    wait: &WaitState,
    cwd: &str,
    model: &str,
    handoff: bool,
) -> Result<Value, String> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err("缺少工作区路径".into());
    }
    let cwd = cwd.to_string();
    let runtime = crate::platforms::grok::runtime_for_creation(store, &cwd, model.trim())?;
    // At asynchronous execution time, check the actual routed account again
    // before writing project rules or creating a target session.
    if handoff {
        runtime.verify_handoff_account()?;
    }
    match crate::commands::ensure_workspace_rule(&cwd) {
        Ok(true) => eprintln!("[workspace] grok 项目写入 linger 规则: {cwd}"),
        Ok(false) => {}
        Err(error) => eprintln!("[workspace] grok 项目写规则失败 {cwd}: {error}"),
    }
    runtime.attach_wait(wait);
    let linger_id = runtime.create_session(&cwd)?;
    let acp = linger_id
        .strip_prefix(crate::platforms::GROK_SESSION_PREFIX)
        .unwrap_or(linger_id.as_str());
    crate::platforms::grok::seed_session_on(&runtime, store, &linger_id, &cwd, acp)?;
    request_state_push();
    Ok(json!({ "ok": true, "sessionId": linger_id, "engine": "grok" }))
}

/// 标题栏是 Grok、当前会话还是 Cursor UUID 时：收编成 `grok-<acp>`，之后发送走 ACP。
/// 已经是 grok- 则原样返回。Cursor 路径、composerLive、SQLite 轮询都不碰旧 UUID。
#[tauri::command(async)]
pub fn linger_ensure_grok_session(
    session_id: String,
    cwd: Option<String>,
    workspace: Option<String>,
    store: State<Store>,
    wait: State<WaitState>,
) -> Result<Value, String> {
    let session_id = session_id.trim().to_string();
    if session_id.is_empty() {
        return Err("缺少会话 id".into());
    }
    if crate::platforms::is_grok_id(&session_id) {
        return Ok(json!({ "ok": true, "sessionId": session_id, "engine": "grok" }));
    }
    // 已经是 Grok CLI 的 mcp 会话。再收编会新开一个 ACP 会话，原对话对不上。
    if session_platform(&store, &session_id).as_deref() == Some("grok") {
        return Ok(json!({ "ok": true, "sessionId": session_id, "engine": "grok" }));
    }
    let cwd = cwd
        .or(workspace)
        .or_else(|| {
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .and_then(|s| s.workspace.clone())
            })
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少工作区路径".to_string())?;
    log_cmd(
        "linger_ensure_grok_session",
        &format!("from={session_id} cwd={cwd}"),
    );
    let _ = crate::commands::ensure_workspace_rule(&cwd);
    let runtime = crate::platforms::grok::runtime_for_new(&store)?;
    runtime.attach_wait(&wait);
    let linger_id = runtime.create_session(&cwd)?;
    let acp = linger_id
        .strip_prefix(crate::platforms::GROK_SESSION_PREFIX)
        .unwrap_or(linger_id.as_str())
        .to_string();
    let rekey = || {
        wait.abort_session_waits(&session_id);
        if !store.op_rekey_session(&session_id, &linger_id)? {
            return Err(format!("session not found: {session_id}"));
        }
        let _ = store.op_restamp_workspace(&linger_id, &cwd);
        store.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == linger_id) {
                sess.extra.insert("platform".into(), json!("grok"));
                sess.extra.insert("acpSessionId".into(), json!(acp));
                if let Some(profile) = runtime.account() {
                    sess.extra.insert(crate::client_accounts::managed::SESSION_ACCOUNT.into(), json!(profile.id));
                }
            }
        })?;
        Ok(())
    };
    if let Some(profile) = runtime.account() {
        crate::client_accounts::managed::with_binding(&store, crate::client_accounts::Client::Grok, profile, rekey)?;
    } else {
        rekey()?;
    }
    wait.rekey_session(&session_id, &linger_id);
    request_state_push();
    Ok(json!({ "ok": true, "sessionId": linger_id, "engine": "grok" }))
}

/// 读 Grok Bot 桌面端状态（desktop-status.json + 进程存活），不启动、不发包。
#[tauri::command(async)]
pub fn linger_get_grok_bot_status() -> Result<Value, String> {
    log_cmd("linger_get_grok_bot_status", "");
    Ok(crate::platforms::grok_bot::status_json())
}

/// 列出当前账号的 Grok Bot Agent，并补齐还没有 Linger 会话的行。
#[tauri::command(async)]
pub fn linger_list_grok_bot_agents(store: State<Store>) -> Result<Value, String> {
    log_cmd("linger_list_grok_bot_agents", "");
    let _ = crate::platforms::grok_bot::sync_account_scoped_sessions(&store);
    let (agents, source) = crate::platforms::grok_bot::resolve_agents();
    let listed = crate::platforms::grok_bot::agents_list_json(&agents, source);
    if let Err(error) = crate::platforms::grok_bot::ensure_missing_agent_sessions(&store, &agents) {
        eprintln!("[grok-bot] ensure sessions: {error}");
    }
    // Always push so agent bindings / new seeds reach the sidebar.
    request_state_push();
    Ok(listed)
}

#[tauri::command(async)]
pub fn linger_focus_grok_bot_agent(agent_id: String) -> Result<Value, String> {
    log_cmd("linger_focus_grok_bot_agent", &format!("agent={agent_id}"));
    crate::platforms::grok_bot::focus_agent(&agent_id)
}

/// Soft-delete (trash) every Linger session bound to a Grok Bot agent group.
/// Mirrors single-session delete UX: recoverable via session ID / recycle bin.
#[tauri::command(async)]
pub fn linger_delete_grok_bot_agent_group(
    agent_id: Option<String>,
    unbound: Option<bool>,
    skip_protected: Option<bool>,
    store: State<Store>,
    wait: State<WaitState>,
    mobile: State<crate::mobile::MobileState>,
) -> Result<Value, String> {
    let agent_id = agent_id.unwrap_or_default();
    let unbound = unbound.unwrap_or(false);
    log_cmd(
        "linger_delete_grok_bot_agent_group",
        &format!("agent={agent_id} unbound={unbound}"),
    );
    let result = crate::platforms::grok_bot::delete_agent_group_sessions(
        &store,
        &wait,
        agent_id.trim(),
        unbound,
        Some(&mobile),
        skip_protected.unwrap_or(false),
    )?;
    request_state_push();
    Ok(result)
}

/// 侧栏：创建绑定 Bot Agent 的 grokbot-* 会话（platform=grok-bot）。
#[tauri::command(async)]
pub fn linger_create_grok_bot_session(
    cwd: Option<String>,
    workspace: Option<String>,
    agent_id: Option<String>,
    agent_name: Option<String>,
    store: State<Store>,
) -> Result<Value, String> {
    let cwd = cwd
        .or(workspace)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let agent_id = agent_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let agent_name = agent_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if agent_id.is_none() && cwd.is_empty() {
        return Err("请选择 Bot Agent，或提供工作区路径".into());
    }
    log_cmd(
        "linger_create_grok_bot_session",
        &format!("cwd={cwd} agentId={}", agent_id.as_deref().unwrap_or("-")),
    );
    if !cwd.is_empty() {
        match crate::commands::ensure_workspace_rule(&cwd) {
            Ok(true) => eprintln!("[workspace] grok-bot ensured linger rule: {cwd}"),
            Ok(false) => {}
            Err(error) => eprintln!("[workspace] grok-bot rule failed {cwd}: {error}"),
        }
    }
    let status = crate::platforms::grok_bot::read_desktop_status();
    let linger_id = if let Some(ref id) = agent_id {
        crate::platforms::grok_bot::bind_agent_session(&store, &cwd, id, agent_name.as_deref())?
    } else {
        let linger_id = crate::platforms::grok_bot::mint_session_id();
        crate::platforms::grok_bot::seed_unbound_session(&store, &linger_id, &cwd, agent_name.as_deref())?;
        linger_id
    };
    if let Some(ref id) = agent_id {
        let _ = crate::platforms::grok_bot::focus_agent(id);
    }
    request_state_push();
    Ok(json!({
        "ok": true,
        "sessionId": linger_id,
        "engine": "grok-bot",
        "botAgentId": agent_id,
        "botAgentName": agent_name,
        "desktop": status.to_json(),
        "controlChannel": crate::platforms::grok_bot::CONTROL_CHANNEL,
        "note": status.note.clone(),
    }))
}
#[tauri::command(async)]
pub fn linger_resync_grok_bot_session(
    session_id: String,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd(
        "linger_resync_grok_bot_session",
        &format!("id={session_id}"),
    );
    let n = crate::platforms::grok_bot::reconcile_session_from_cdp(&store, &session_id)?;
    request_state_push();
    Ok(json!({ "ok": true, "sessionId": session_id, "appended": n }))
}

#[tauri::command(async)]
pub fn linger_open_grok_bot_app() -> Result<Value, String> {
    log_cmd("linger_open_grok_bot_app", "");
    crate::platforms::grok_bot::open_app_via_deep_link()
}

#[tauri::command(async)]
pub fn reply_delivery_status(
    session_id: String,
    delivery_id: String,
    store: State<Store>,
    wait: State<WaitState>,
) -> Result<Value, String> {
    if delivery_id.is_empty() || delivery_id.len() > 256 || delivery_id.chars().any(char::is_control) {
        return Err("无效的投递标识".into());
    }
    if !store.read(|data| data.sessions.sessions.iter().any(|session| session.id == session_id)) {
        return Err("会话不存在".into());
    }
    Ok(read_reply_delivery_status(&store, &wait, &session_id, &delivery_id).unwrap_or_else(|| json!({
        "ok":false,"deliveryUnknown":true,"requestId":delivery_id,
        "error":"此投递没有可核对的回执，请查看原会话；确认未发送后再重新排队"
    })))
}

pub(crate) fn read_reply_delivery_status(store:&Store,wait:&WaitState,session:&str,id:&str)->Option<Value>{
    if session_is_antigravity(store, session) {
        crate::platforms::antigravity_desktop::delivery_status(store, wait, session, id)
    } else if crate::platforms::is_grok_bot_id(session)
        || session_platform(store, session).as_deref() == Some(crate::platforms::GROK_BOT_PLATFORM)
    {
        crate::platforms::grok_bot::delivery_status(store, session, id)
    } else if crate::platforms::chatgpt_native::is_silent(store,session){
        crate::platforms::chatgpt_native::delivery_status(store,wait,session,id)
    }else{
        crate::platforms::chatgpt_delivery::query_status(store,session,id)
    }
}

#[tauri::command(async)]
pub fn submit_reply(
    session_id: String,
    text: String,
    delivery_id: Option<String>,
    expected_recycle_version: Option<u64>,
    expected_lifecycle_revision: Option<u64>,
    store: State<Store>,
    wait: State<WaitState>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd("submit_reply", &format!("session={session_id}"));
    let _lifecycle = expected_lifecycle_revision.map(crate::platforms::chatgpt_lifecycle::SendRevision::enter);
    submit_desktop_reply(&store, &wait, &bridge, &session_id, text, Vec::new(), delivery_id.as_deref(), expected_recycle_version, None)
}

/// images 原样回传 bridge；本地落盘时以 `![name](data:mime;base64,…)` 编进
/// `Message.body`，与助手侧（`bridge::persist_wait_request_to_store`）用同一个函数。
#[tauri::command(async)]
pub fn submit_reply_payload(
    session_id: String,
    text: String,
    images: Option<Vec<Value>>,
    delivery_id: Option<String>,
    expected_recycle_version: Option<u64>,
    expected_lifecycle_revision: Option<u64>,
    after_user_message_id: Option<String>,
    store: State<Store>,
    wait: State<WaitState>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd(
        "submit_reply_payload",
        &format!(
            "session={session_id} images={}",
            images.as_ref().map(|v| v.len()).unwrap_or(0)
        ),
    );
    let _lifecycle = expected_lifecycle_revision.map(crate::platforms::chatgpt_lifecycle::SendRevision::enter);
    submit_desktop_reply(
        &store, &wait, &bridge, &session_id, text, images.unwrap_or_default(),
        delivery_id.as_deref(), expected_recycle_version, after_user_message_id.as_deref(),
    )
}

pub(crate) fn submit_desktop_reply(
    store: &Store, wait: &WaitState, bridge: &LingerBridge, session: &str, text: String,
    images: Vec<Value>, delivery: Option<&str>, expected: Option<u64>, after_user_message_id: Option<&str>,
) -> Result<Value, String> {
    crate::session_list::guard_visible(store, session)?;
    let _activity = store.reserve_reply(session, expected)?;
    let fixed = delivery.is_some_and(|id| id.starts_with("auto-") || id.starts_with("auto:"));
    if fixed && store.read(|data| {
        data.sessions.recycle_generation(session) != 0
            && !crate::session_list::desktop_auto_reply_enabled(&data.settings, session, crate::store::now_ms())
    }) {
        return Err("该会话的固定自动回复已停用".into());
    }
    let _stamp = fixed.then(crate::busy_auto::stamp_next_reply);
    let result = if let Some(user_message_id) = after_user_message_id {
        let delivery = delivery.filter(|id| !id.is_empty() && !fixed).ok_or("待发消息缺少有效的投递标识")?;
        crate::session_autonomy_runtime::guard_send(session, false)?;
        crate::platforms::chatgpt_native::submit_after_cancel(store, wait, session, text, images, delivery, user_message_id)
    } else if session_is_chatgpt(store, session) {
        resolve_chatgpt_reply_with_delivery(store, wait, session, text, images,
            crate::platforms::chatgpt_desktop::SendOrigin::Desktop, delivery)
    } else if session_is_antigravity(store, session) {
        crate::platforms::antigravity_desktop::submit_with_delivery(store, wait, session, text, images, delivery)
    } else {
        resolve_or_resume_with_delivery(store, wait, bridge, session, text, images, delivery)
    }?;
    if result == true && fixed {
        // The transport has accepted the reply. Do not invite a second send
        // if stamping this historical fact fails.
        if let Err(error) = store.remember_fixed_reply(session) {
            eprintln!("[auto-reply] could not record successful reply: {error}");
        }
        request_state_push();
    }
    Ok(result)
}

#[tauri::command(async)]
pub fn stop_session(
    session_id: String,
    antigravity_stop_target: Option<String>,
    store: State<Store>,
    wait: State<WaitState>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd("stop_session", &format!("session={session_id}"));
    stop_session_and_close(&store, &wait, &bridge, &session_id, antigravity_stop_target.as_deref())
}

/// 桌面和手机的显式中断共用此处；后台停止不改变正在查看的会话。
pub(crate) fn stop_session_and_close(
    store: &Store,
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
    turn: Option<&str>,
) -> Result<Value, String> {
    crate::session_autonomy_runtime::guard_user_stop(session_id)?;
    let revision = store.read(|data| data.sessions.active_revision);
    let mut result = crate::autochat::session_stop::stop_session_for_turn(wait, bridge, session_id, turn)?;
    let busy = wait.busy_session_ids();
    let closed = if result["stopOutcome"].is_string() && busy.iter().any(|id| id == session_id) {
        result["keepSessionOpen"] = json!(true);
        Ok(false)
    } else {
        store.op_close_stopped_sessions(&[session_id], &busy, revision)
    };
    request_state_push();
    closed.map_err(|error| format!("已中断，但关闭会话失败：{error}"))?;
    Ok(result)
}

pub(crate) fn stop_sessions_and_close(
    store: &Store,
    wait: &WaitState,
    bridge: &LingerBridge,
    session_ids: Vec<String>,
    turns: Option<&serde_json::Map<String, Value>>,
) -> Result<Value, String> {
    let revision = store.read(|data| data.sessions.active_revision);
    let result = crate::autochat::session_stop::stop_sessions_for_turns(
        wait, bridge, session_ids, turns, crate::session_autonomy_runtime::guard_user_stop,
    );
    let busy = wait.busy_session_ids();
    let stopped: Vec<&str> = result["stopped"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["sessionId"].as_str()?;
            (!entry["result"]["stopOutcome"].is_string() || !busy.iter().any(|busy_id| busy_id == id))
                .then_some(id)
        })
        .collect();
    let closed = store.op_close_stopped_sessions(&stopped, &busy, revision);
    request_state_push();
    closed.map_err(|error| format!("已中断，但关闭会话失败：{error}"))?;
    Ok(result)
}

#[tauri::command(async)]
pub fn stop_sessions(
    session_ids: Vec<String>,
    antigravity_stop_targets: Option<serde_json::Map<String, Value>>,
    store: State<Store>,
    wait: State<WaitState>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd("stop_sessions", &format!("n={}", session_ids.len()));
    stop_sessions_and_close(&store, &wait, &bridge, session_ids, antigravity_stop_targets.as_ref())
}

const LIVE_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) fn composer_id_of_session(session_id: &str) -> Result<String, String> {
    crate::platforms::reject_unwired_grok(session_id)?;
    let last = session_id.trim().rsplit(':').next().unwrap_or("").trim();
    if crate::cursor_identity::looks_like_composer_id(last) {
        Ok(last.to_string())
    } else {
        Err("会话未挂上 Cursor 对话".into())
    }
}

pub(crate) fn set_composer_mode(
    bridge: &LingerBridge,
    session_id: &str,
    mode: &str,
) -> Result<Value, String> {
    let composer_id = composer_id_of_session(session_id)?;
    let mode = normalize_composer_mode(Some(mode));
    let client = crate::autochat::session_resume::resolve_submit_client(bridge, &composer_id)?;
    bridge.send_command(
        &client,
        "composer.setMode",
        json!({ "composerId": composer_id, "mode": mode }),
        Some(LIVE_COMMAND_TIMEOUT),
    )?;
    bridge.note_set_mode(&composer_id, &mode);
    request_state_push();
    Ok(json!({ "ok": true, "unifiedMode": mode }))
}

#[tauri::command(async)]
pub fn linger_set_composer_mode(
    session_id: String,
    mode: String,
    store: State<Store>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd(
        "linger_set_composer_mode",
        &format!("session={session_id} mode={mode}"),
    );
    if session_is_grok_cli(&store, &session_id) {
        return set_grok_session_mode(&store, &session_id, &mode);
    }
    if session_acp_spec(&store, &session_id).is_some() || session_is_chatgpt(&store, &session_id)
        || session_is_antigravity(&store, &session_id) || session_is_grok_bot(&store, &session_id) {
        return set_owned_session_mode(&store, &session_id, &mode);
    }
    set_composer_mode(&bridge, &session_id, &mode)
}

pub(crate) fn set_owned_session_mode(store: &Store, session_id: &str, mode: &str) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(session_id)?;
    if session_is_chatgpt(store, session_id) {
        return Err("ChatGPT 客户端没有接入会话模式切换，请使用模型、推理强度和速度设置".into());
    }
    if session_is_antigravity(store, session_id) {
        return Err("当前 Antigravity 客户端未提供可切换的会话模式，请在原生客户端设置".into());
    }
    if session_is_grok_bot(store, session_id) {
        return Err("Grok Bot 未提供会话模式切换接口，请在 Bot 中设置".into());
    }
    let mode = mode.trim();
    if mode.is_empty() {
        return Err("缺少模式".into());
    }
    let spec = session_acp_spec(store, session_id).ok_or_else(|| "此客户端不支持会话模式切换".to_string())?;
    if !spec.modes_selectable {
        return Err(format!("{} 没有可切换的会话模式，agent 目录不作为模式", spec.label));
    }
    if !crate::platforms::acp_cli::catalog_contains_mode(spec, store, session_id, mode) {
        return Err(format!("{} 不支持此会话模式：{mode}", spec.label));
    }
    let engine = spec.engine;
    let runtime = crate::platforms::acp_cli::runtime_for_session(spec, store, session_id)?;
    if let Some(acp) = runtime.bound_acp(session_id) {
        crate::platforms::acp_cli::set_bound_mode(&runtime, &acp, mode)?;
    }
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == session_id) {
            session
                .extra
                .insert("preferredMode".into(), json!(mode));
        }
    })?;
    request_state_push();
    Ok(json!({ "ok": true, "engine": engine, "mode": mode, "preferredMode": mode }))
}

fn composer_model_params(raw: Option<&Value>) -> Vec<Value> {
    raw.and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let id = row.get("id").and_then(Value::as_str)?.trim();
                    let value = row.get("value").and_then(Value::as_str)?;
                    if id.is_empty() {
                        return None;
                    }
                    Some(json!({ "id": id, "value": value }))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tauri::command(async)]
pub fn linger_set_composer_model(
    session_id: String,
    model: String,
    max_mode: bool,
    model_params: Option<Value>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd(
        "linger_set_composer_model",
        &format!("session={session_id} model={model} max={max_mode}"),
    );
    apply_composer_model(
        &bridge,
        &session_id,
        &model,
        max_mode,
        composer_model_params(model_params.as_ref()),
    )
}

pub(crate) fn apply_composer_model(
    bridge: &LingerBridge,
    session_id: &str,
    model: &str,
    max_mode: bool,
    params: Vec<Value>,
) -> Result<Value, String> {
    let composer_id = composer_id_of_session(session_id)?;
    let model = model.trim().to_string();
    let client = crate::autochat::session_resume::resolve_submit_client(bridge, &composer_id)?;
    bridge.send_command(
        &client,
        "composer.setModel",
        json!({
            "composerId": composer_id,
            "model": model,
            "maxMode": max_mode,
            "modelParams": params,
        }),
        Some(LIVE_COMMAND_TIMEOUT),
    )?;
    let live = json!({
        "modelName": if model.is_empty() { Value::Null } else { Value::from(model.clone()) },
        "maxMode": max_mode,
        "params": params,
    });
    bridge.note_set_model(&composer_id, live.clone());
    request_state_push();
    Ok(json!({ "ok": true, "modelConfig": live }))
}

/// 这条会话属于哪个 ACP CLI 引擎（Claude 等）：先看 id 前缀，再看 `platform`。
pub(crate) fn session_acp_spec(
    store: &Store,
    session_id: &str,
) -> Option<&'static crate::platforms::acp_cli::AcpEngineSpec> {
    if let Some(spec) = crate::platforms::acp_cli::spec_for_id(session_id) {
        return Some(spec);
    }
    let platform = session_platform(store, session_id)?;
    crate::platforms::acp_cli::spec_for_engine(&platform)
}

pub(crate) fn session_is_chatgpt(store: &Store, session_id: &str) -> bool {
    if crate::platforms::is_chatgpt_id(session_id) {
        return true;
    }
    session_platform(store, session_id).as_deref() == Some(crate::platforms::CHATGPT_PLATFORM)
}

pub(crate) fn session_is_antigravity(store: &Store, session_id: &str) -> bool {
    if crate::platforms::is_antigravity_id(session_id) {
        return true;
    }
    session_platform(store, session_id).as_deref() == Some(crate::platforms::ANTIGRAVITY_PLATFORM)
}

pub(crate) fn session_is_grok_bot(store: &Store, session_id: &str) -> bool {
    crate::platforms::is_grok_bot_id(session_id)
        || session_platform(store, session_id).as_deref() == Some(crate::platforms::grok_bot::GROK_BOT_PLATFORM)
}

fn owned_model_snapshot(store: &Store, session_id: &str) -> Result<Value, String> {
    if crate::platforms::chatgpt_native::is_silent(store, session_id) { return crate::platforms::chatgpt_native::model_snapshot(store, session_id); }
    if session_is_chatgpt(store, session_id) { return crate::platforms::chatgpt_desktop::model_snapshot(store, session_id); }
    if session_is_antigravity(store, session_id) { return crate::platforms::antigravity_desktop::model_snapshot(store, session_id); }
    let spec=session_acp_spec(store, session_id).ok_or("此会话不支持独立模型设置")?;
    let (model,effort,params)=store.read(|data| {
        let row=data.sessions.sessions.iter().find(|s|s.id==session_id).ok_or("会话不存在")?;
        Ok::<_,String>((row.extra.get("preferredModel").and_then(Value::as_str).unwrap_or("").to_owned(),
            row.extra.get("preferredEffort").and_then(Value::as_str).unwrap_or("").to_owned(),
            row.extra.get("preferredModelParams").cloned().unwrap_or(json!([]))))
    })?;
    let models=crate::platforms::acp_cli::catalog_models(spec,store,session_id);
    let selected = models.as_array().and_then(|rows| rows.iter().find(|row| row["id"] == model));
    let effort = if effort.is_empty() { selected.and_then(|row| row["efforts"].as_array())
        .and_then(|rows| rows.iter().find(|row| row["default"] == true)).and_then(|row| row["id"].as_str()).unwrap_or("").to_owned() } else { effort };
    let params = selected.and_then(|row| row["params"].as_array()).map(|defs| defs.iter().filter_map(|def| {
        let saved = params.as_array().and_then(|rows| rows.iter().find(|row| row["id"] == def["id"]));
        let values = def["values"].as_array()?;
        let choice = values.iter().find(|value| saved.is_some_and(|row| row["value"] == value["value"]))
            .or_else(|| values.iter().find(|value| value["default"] == true))?;
        Some(json!({"id":def["id"],"value":choice["value"]}))
    }).collect::<Vec<_>>()).unwrap_or_default();
    let label=models.as_array().and_then(|rows|rows.iter().find(|row|row["id"]==model)).and_then(|row|row["name"].as_str()).unwrap_or(&model);
    let effort_label = models.as_array().and_then(|rows| rows.iter().find(|row| row["id"] == model))
        .and_then(|row| row["efforts"].as_array()).and_then(|rows| rows.iter().find(|row| row["id"] == effort))
        .and_then(|row| row["label"].as_str()).unwrap_or(&effort);
    Ok(json!({"ok":true,"engine":spec.engine,"model":model,"modelLabel":if label.is_empty(){"选择模型"}else{label},
        "effort":effort,"effortLabel":effort_label,"models":models,"params":params}))
}

pub(crate) fn apply_owned_session_params(store: &Store, session_id: &str, params: &Value) -> Result<(), String> {
    crate::workflows::runtime::guard_send(session_id)?;
    let spec = session_acp_spec(store, session_id).ok_or("此客户端未提供独立模型参数")?;
    let runtime = crate::platforms::acp_cli::runtime_for_session(spec, store, session_id)?;
    crate::platforms::acp_cli::set_session_params(&runtime, store, session_id, params)
}

pub(crate) fn set_owned_session_model(
    store: &Store,
    session_id: &str,
    model: &str,
    effort: &str,
) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(session_id)?;
    let model = model.trim();
    let effort = effort.trim();
    if session_is_chatgpt(store, session_id) {
        if crate::platforms::chatgpt_native::is_silent(store, session_id) { return crate::platforms::chatgpt_native::set_model_options(store, session_id, model, effort, None); }
        return crate::platforms::chatgpt_desktop::set_model_options(store, session_id, model, effort, None);
    }
    if session_is_antigravity(store, session_id) {
        return crate::platforms::antigravity_desktop::set_model_options(store, session_id, model, effort);
    } else if let Some(spec) = session_acp_spec(store, session_id) {
        if !crate::platforms::acp_cli::catalog_contains_model(spec, store, session_id, model) {
            return Err(format!("{} 不支持此模型", spec.label));
        }
        let runtime = crate::platforms::acp_cli::runtime_for_session(spec, store, session_id)?;
        if let Some(acp) = runtime.bound_acp(session_id) {
            let effort_id = crate::platforms::acp_cli::effort_config_id(spec, store, session_id);
            crate::platforms::acp_cli::set_bound_model(
                &runtime,
                &acp,
                model,
                effort,
                effort_id.as_deref(),
            )?;
            runtime.sync_catalog(store, session_id);
        } else if !effort.is_empty() && !crate::platforms::acp_cli::catalog_models(spec,store,session_id).as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == model))
            .and_then(|row| row["efforts"].as_array()).is_some_and(|rows| rows.iter().any(|row| row["id"] == effort)) {
            return Err(format!("{} 未提供此模型的所选推理档位",spec.label));
        }
    }
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == session_id) {
            session
                .extra
                .insert("preferredModel".into(), json!(model));
            session
                .extra
                .insert("preferredEffort".into(), json!(effort));
            if let Some(spec) = crate::platforms::acp_cli::spec_for_session(&session.id, session.extra.get("platform").and_then(Value::as_str)) {
                let defs = session.extra.get(&spec.models_key()).and_then(Value::as_array)
                    .and_then(|rows| rows.iter().find(|row| row["id"] == model)).and_then(|row| row["params"].as_array());
                let retained = session.extra.get("preferredModelParams").and_then(Value::as_array).map(|params| params.iter().filter(|param|
                    defs.is_some_and(|defs| defs.iter().any(|def| def["id"] == param["id"] && def["values"].as_array()
                        .is_some_and(|values| values.iter().any(|value| value["value"] == param["value"]))))).cloned().collect::<Vec<_>>()).unwrap_or_default();
                session.extra.insert("preferredModelParams".into(),json!(retained));
            }
        }
    })?;
    request_state_push();
    owned_model_snapshot(store, session_id)
}

pub(crate) fn session_is_grok_cli(store: &Store, session_id: &str) -> bool {
    if crate::platforms::is_grok_bot_id(session_id) || crate::platforms::is_grok_id(session_id) {
        return crate::platforms::is_grok_id(session_id);
    }
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.extra.get("platform"))
            .and_then(Value::as_str)
            == Some("grok")
    })
}

fn grok_disk_id(store: &Store, session_id: &str) -> Option<String> {
    let from_extra = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| {
                ["grokSessionId", "acpSessionId"]
                    .into_iter()
                    .find_map(|key| {
                        session
                            .extra
                            .get(key)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_string)
                    })
            })
    });
    if from_extra.is_some() {
        return from_extra;
    }
    session_id
        .strip_prefix(crate::platforms::GROK_SESSION_PREFIX)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn read_grok_model_catalog() -> Vec<Value> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    if let Some(home) = home {
        let path = std::path::PathBuf::from(home)
            .join(".grok")
            .join("models_cache.json");
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                let models = crate::platforms::grok::model_catalog_from_cache(&value);
                if !models.is_empty() {
                    return models;
                }
            }
        }
    }
    Vec::new()
}

fn grok_model_catalog() -> Vec<Value> {
    let models = read_grok_model_catalog();
    if models.is_empty() { fallback_grok_catalog() } else { models }
}

fn fallback_grok_catalog() -> Vec<Value> {
    fn efforts(ids: &[&str], default_id: &str) -> Vec<Value> {
        ids.iter()
            .map(|id| {
                json!({
                    "id": id,
                    "label": id,
                    "default": *id == default_id,
                })
            })
            .collect()
    }
    let full = efforts(&["xhigh", "high", "medium", "low"], "high");
    let older = efforts(&["high", "medium", "low"], "high");
    vec![
        json!({"id":"grok-4.7","name":"grok-4.7","label":"Grok 4.7","supportsReasoningEffort":true,"efforts": full.clone()}),
        json!({"id":"grok-4.7-build-fast","name":"grok-4.7-build-fast","label":"Grok 4.7 Fast","supportsReasoningEffort":true,"efforts": full.clone()}),
        json!({"id":"grok-4.6","name":"grok-4.6","label":"Grok 4.6","supportsReasoningEffort":true,"efforts": full}),
        json!({"id":"grok-4.5","name":"grok-4.5","label":"Grok 4.5","supportsReasoningEffort":true,"efforts": older}),
    ]
}

fn catalog_row<'a>(models: &'a [Value], model: &str) -> Option<&'a Value> {
    models.iter().find(|row| {
        row.get("id").and_then(Value::as_str) == Some(model)
            || row.get("name").and_then(Value::as_str) == Some(model)
    })
}

fn effort_rows(row: Option<&Value>) -> Vec<Value> {
    row.and_then(|row| row.get("efforts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

const NOTE_FILE_MATCH: &str = "与这条 Grok CLI 会话一致。";
const NOTE_REMEMBER: &str = "已记下，下次从 Linger 发送时生效。";
const NOTE_FILE_WROTE: &str =
    "已写进 Grok CLI 的会话文件。正在跑的这一轮仍用原来的档位，下一轮按新的来。";
const NOTE_APPLIED: &str = "已切到这条 Grok 会话。正在生成的这一轮仍用原来的档位。";

/// 新建 Grok 会话时还没有会话号。清单来自本机模型缓存，默认选第一项和它的默认档位。
pub(crate) fn grok_compose_models() -> Value {
    grok_compose_catalog(read_grok_model_catalog())
}

pub(crate) fn grok_compose_models_for_accounts(store: &Store) -> Value {
    match crate::platforms::grok::runtime_for_new(store).and_then(|runtime| runtime.account_catalog()) {
        Ok(Some((models, model))) => grok_compose_catalog_with_default(models, &model),
        Ok(None) => grok_compose_models(),
        Err(error) => json!({"ok":false,"engine":"grok","models":[],"error":error}),
    }
}

fn grok_compose_catalog(models: Vec<Value>) -> Value {
    grok_compose_catalog_with_default(models, "")
}

fn grok_compose_catalog_with_default(models: Vec<Value>, default: &str) -> Value {
    if models.is_empty() {
        return json!({"ok":false,"engine":"grok","models":[],"error":"Grok 客户端尚未提供模型清单，请在客户端刷新后重试"});
    }
    let model = catalog_row(&models, default).or_else(|| models.first())
        .and_then(|row| row.get("id").or_else(|| row.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let efforts = effort_rows(catalog_row(&models, &model));
    let effort = efforts
        .iter()
        .find(|item| item.get("default").and_then(Value::as_bool) == Some(true))
        .or_else(|| efforts.first())
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    grok_model_payload(
        &models,
        &model,
        &effort,
        "新建会话的第一句按这里的模型和档位发出。",
    )
}

fn grok_model_payload(models: &[Value], model: &str, effort: &str, note: &str) -> Value {
    let row = catalog_row(models, model);
    let model_label = row
        .and_then(|row| row.get("label"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .unwrap_or(if model.is_empty() { "模型" } else { model });
    let efforts = effort_rows(row);
    let effort_label = efforts
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(effort))
        .and_then(|item| item.get("label"))
        .and_then(Value::as_str)
        .unwrap_or(effort);
    json!({
        "ok": true,
        "engine": "grok",
        "model": model,
        "modelLabel": model_label,
        "effort": effort,
        "effortLabel": effort_label,
        "maxMode": false,
        "params": [],
        "models": models,
        "efforts": efforts,
        "note": note,
    })
}

/// Linger 里选过的模型优先，离线会话也能留住。会话文件只在还没选过时显示 CLI 当时的档。
fn shown_grok_model(
    file_model: &str,
    file_effort: &str,
    remembered: Option<&(String, String)>,
    saved_model: &str,
    saved_effort: &str,
) -> (String, String) {
    let pick = |model: &str, effort: &str| {
        let model = model.trim();
        if model.is_empty() {
            return None;
        }
        Some((model.to_string(), effort.trim().to_string()))
    };
    if let Some(saved) = pick(saved_model, saved_effort) {
        return saved;
    }
    if let Some((model, effort)) = remembered {
        if let Some(choice) = pick(model, effort) {
            return choice;
        }
    }
    pick(file_model, file_effort).unwrap_or_default()
}

fn file_model_of(session_id_on_disk: Option<&str>, root: Option<&Path>) -> (String, String) {
    let Some(id) = session_id_on_disk else {
        return (String::new(), String::new());
    };
    let summary = match root {
        Some(root) => crate::platforms::grok_file::session_summary_in(root, id),
        None => crate::platforms::grok_file::session_summary(id),
    };
    summary
        .as_ref()
        .map(crate::platforms::grok::summary_model_fields)
        .unwrap_or_default()
}

fn grok_model_snapshot(store: &Store, session_id: &str) -> Result<Value, String> {
    grok_model_snapshot_in(store, session_id, None)
}

fn grok_model_snapshot_in(
    store: &Store,
    session_id: &str,
    root: Option<&Path>,
) -> Result<Value, String> {
    let runtime = crate::platforms::grok::runtime_for_session(store, session_id)?;
    let models = runtime.account_catalog()?.map(|(models, _)| models).unwrap_or_else(grok_model_catalog);
    let account_root = runtime.account().and_then(|_| runtime.sessions_root());
    let (file_model, file_effort) = file_model_of(grok_disk_id(store, session_id).as_deref(), root.or(account_root.as_deref()));
    let (saved_model, saved_effort) = saved_model_choice(store, session_id);
    let remembered = runtime.remembered_model(session_id);
    let (model, effort) = shown_grok_model(
        &file_model,
        &file_effort,
        remembered.as_ref(),
        &saved_model,
        &saved_effort,
    );
    let chose = !saved_model.trim().is_empty()
        || remembered
            .as_ref()
            .is_some_and(|(model, _)| !model.trim().is_empty());
    let note = if chose {
        "从 Linger 接着发时按这个模型和档位。"
    } else if file_model.is_empty() {
        "从 Linger 接着发时生效。原来的 Grok 窗口里，这一轮仍用它自己的档位。"
    } else {
        NOTE_FILE_MATCH
    };
    Ok(grok_model_payload(&models, &model, &effort, note))
}

fn saved_model_choice(store: &Store, session_id: &str) -> (String, String) {
    store.read(|data| {
        let Some(session) = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
        else {
            return (String::new(), String::new());
        };
        let text = |key: &str| {
            session
                .extra
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        (text("preferredModel"), text("preferredEffort"))
    })
}

/// Grok CLI 认的模式。Cursor 的 Agent / Ask 只在这里折成对应档，避免旧页面把 `default` 先收成 `agent`。
pub(crate) fn normalize_grok_mode(raw: &str) -> Result<&'static str, String> {
    match raw.trim() {
        "default" | "normal" => Ok("default"),
        "plan" => Ok("plan"),
        "auto" => Ok("auto"),
        "bypassPermissions" | "bypass" | "yolo" | "always" => Ok("bypassPermissions"),
        "agent" => Ok("bypassPermissions"),
        "chat" | "ask" => Ok("default"),
        _ => Err("没有这个 Grok 模式".into()),
    }
}

fn remember_preferred_mode(store: &Store, session_id: &str, mode: &str) -> Result<(), String> {
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
        {
            session.extra.insert("preferredMode".into(), json!(mode));
        }
    })?;
    Ok(())
}

pub(crate) fn set_grok_session_mode(
    store: &Store,
    session_id: &str,
    mode: &str,
) -> Result<Value, String> {
    let next = normalize_grok_mode(mode)?;
    let runtime = crate::platforms::grok::runtime_for_session(store, session_id)?;
    let bound = runtime.bound_acp(session_id);
    if let Some(acp) = bound.as_deref() {
        let already_plan = next == "plan" && crate::platforms::grok_file::plan_mode_engaged(acp);
        if !already_plan {
            runtime.set_session_mode(acp, next)?;
        }
    }
    remember_preferred_mode(store, session_id, next)?;
    request_state_push();
    let note = if bound.is_some() {
        "已写进这条会话。下一句从 Linger 发出去时按这个模式。正在生成的这一句不会换。"
    } else {
        "已记下，下次从 Linger 发送时生效。原来的 Grok 窗口里，这一轮仍用它自己的模式。"
    };
    Ok(json!({
        "ok": true,
        "engine": "grok",
        "mode": next,
        "unifiedMode": next,
        "note": note,
    }))
}

fn remember_preferred(
    store: &Store,
    session_id: &str,
    model: &str,
    effort: &str,
) -> Result<(), String> {
    crate::platforms::grok::runtime_for_session(store, session_id)?.remember_model(session_id, model, effort);
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
        {
            session.extra.insert("preferredModel".into(), json!(model));
            session
                .extra
                .insert("preferredEffort".into(), json!(effort));
        }
    })?;
    Ok(())
}

fn set_grok_session_model(
    store: &Store,
    session_id: &str,
    model: &str,
    effort: &str,
) -> Result<Value, String> {
    set_grok_session_model_in(store, session_id, model, effort, None)
}

fn set_grok_session_model_in(
    store: &Store,
    session_id: &str,
    model: &str,
    effort: &str,
    sessions_root: Option<&Path>,
) -> Result<Value, String> {
    let current = grok_model_snapshot_in(store, session_id, sessions_root)?;
    let models = current["models"].as_array().cloned().unwrap_or_default();
    let cur_model = current
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cur_effort = current
        .get("effort")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let next_model = if model.trim().is_empty() {
        cur_model.clone()
    } else {
        model.trim().to_string()
    };
    let mut next_effort = if effort.trim().is_empty() {
        cur_effort.clone()
    } else {
        effort.trim().to_string()
    };
    if next_model != cur_model {
        let efforts = effort_rows(catalog_row(&models, &next_model));
        let still = efforts
            .iter()
            .any(|item| item.get("id").and_then(Value::as_str) == Some(next_effort.as_str()));
        if !still {
            next_effort = efforts
                .iter()
                .find(|item| item.get("default").and_then(Value::as_bool) == Some(true))
                .or_else(|| efforts.first())
                .and_then(|item| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
    }
    if next_model == cur_model && next_effort == cur_effort {
        return Ok(current);
    }
    if next_model.is_empty() {
        return Err("还没有可以切换的模型".into());
    }
    let runtime = crate::platforms::grok::runtime_for_session(store, session_id)?;
    if runtime.account().is_some() && catalog_row(&models, &next_model).is_none() {
        return Err("当前 Grok CLI 账号未提供所选模型".into());
    }
    let disk_id = grok_disk_id(store, session_id);
    let account_root = runtime.account().and_then(|_| runtime.sessions_root());
    let write_result = match (disk_id.as_deref(), sessions_root.or(account_root.as_deref())) {
        (Some(id), Some(root)) => {
            crate::platforms::grok_file::write_session_model_in(root, id, &next_model, &next_effort)
        }
        (Some(id), None) => {
            crate::platforms::grok_file::write_session_model(id, &next_model, &next_effort)
        }
        (None, _) => Ok(false),
    };
    let wrote = matches!(write_result, Ok(true));
    // 只改已经绑上的会话。离线会话不去 session/load：加载失败会把这次选择判成失败。
    let acp = runtime.bound_acp(session_id);
    let applied = if let Some(acp) = acp.as_deref() {
        match push_grok_config(
            &runtime,
            &models,
            acp,
            &next_model,
            &next_effort,
            &cur_model,
            &cur_effort,
        ) {
            Ok(applied) => Some(applied),
            Err(err) => {
                eprintln!("[grok] push model failed {err}");
                None
            }
        }
    } else {
        None
    };
    if let Some((applied_model, applied_effort)) = applied {
        if applied_model != next_model || applied_effort != next_effort {
            if let Some(id) = disk_id.as_deref() {
                let rewrite = match sessions_root {
                    Some(root) => crate::platforms::grok_file::write_session_model_in(
                        root,
                        id,
                        &applied_model,
                        &applied_effort,
                    ),
                    None => crate::platforms::grok_file::write_session_model(
                        id,
                        &applied_model,
                        &applied_effort,
                    ),
                };
                if let Err(err) = rewrite {
                    eprintln!("[grok] rewrite summary after config option failed {err}");
                }
            }
        }
        remember_preferred(store, session_id, &applied_model, &applied_effort)?;
        return Ok(grok_model_payload(
            &models,
            &applied_model,
            &applied_effort,
            NOTE_APPLIED,
        ));
    }
    if let Err(err) = &write_result {
        eprintln!("[grok] session file model not written {err}");
    }
    remember_preferred(store, session_id, &next_model, &next_effort)?;
    Ok(grok_model_payload(
        &models,
        &next_model,
        &next_effort,
        if wrote { NOTE_FILE_WROTE } else { NOTE_REMEMBER },
    ))
}

fn push_grok_config(
    runtime: &std::sync::Arc<crate::platforms::grok::GrokRuntime>,
    models: &[Value],
    acp: &str,
    next_model: &str,
    next_effort: &str,
    cur_model: &str,
    cur_effort: &str,
) -> Result<(String, String), String> {
    let mut model = next_model.to_string();
    let mut effort = next_effort.to_string();
    let model_changed = model != cur_model;
    if model_changed {
        let result = runtime.set_config_option(acp, "model", &model)?;
        if let Some(applied) = crate::platforms::grok::config_option_value(&result, "model") {
            model = applied;
        }
    }
    let supported = catalog_row(models, &model)
        .and_then(|row| row.get("supportsReasoningEffort"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let send_effort = supported && !effort.is_empty() && (effort != cur_effort || model_changed);
    if send_effort {
        let result = runtime.set_config_option(acp, "reasoning_effort", &effort)?;
        if let Some(applied) =
            crate::platforms::grok::config_option_value(&result, "reasoning_effort")
        {
            effort = applied;
        }
    }
    Ok((model, effort))
}

fn effort_from_params(params: &Value) -> String {
    let Some(rows) = params.as_array() else {
        return String::new();
    };
    rows.iter()
        .find(|row| {
            let id = row.get("id").and_then(Value::as_str).unwrap_or("");
            id.eq_ignore_ascii_case("effort")
                || id.eq_ignore_ascii_case("reasoning")
                || id.eq_ignore_ascii_case("reasoning_effort")
        })
        .and_then(|row| row.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn cursor_model_snapshot(bridge: &LingerBridge, session_id: &str) -> Result<Value, String> {
    let composer_id = composer_id_of_session(session_id)?;
    let live = bridge.composer_live();
    let cfg = live
        .get(&composer_id)
        .and_then(|entry| entry.get("modelConfig"))
        .cloned()
        .unwrap_or(Value::Null);
    let model = cfg
        .get("modelName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let max_mode = cfg.get("maxMode").and_then(Value::as_bool).unwrap_or(false);
    let params = cfg.get("params").cloned().unwrap_or_else(|| json!([]));
    let client = crate::autochat::session_resume::resolve_submit_client(bridge, &composer_id)
        .unwrap_or_default();
    let listed = super::list_models_via(bridge, &client);
    let models = listed.get("models").cloned().unwrap_or_else(|| json!([]));
    let note = listed.get("reason").and_then(Value::as_str).unwrap_or("");
    let effort = effort_from_params(&params);
    let model_label = models
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.get("name").and_then(Value::as_str) == Some(model.as_str()))
                .and_then(|row| row.get("label"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| {
            if model.is_empty() {
                "模型".into()
            } else {
                model.clone()
            }
        });
    Ok(json!({
        "ok": true,
        "engine": "cursor",
        "model": model,
        "modelLabel": model_label,
        "effort": effort,
        "effortLabel": effort,
        "maxMode": max_mode,
        "params": params,
        "models": models,
        "note": note,
    }))
}

pub(crate) fn session_model_json(
    store: &Store,
    bridge: &LingerBridge,
    session_id: &str,
) -> Result<Value, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("缺少会话".into());
    }
    if session_is_grok_bot(store, session_id) {
        return Ok(crate::platforms::grok_bot::model_snapshot());
    }
    if session_is_grok_cli(store, session_id) {
        return grok_model_snapshot(store, session_id);
    }
    if session_acp_spec(store, session_id).is_some() || session_is_chatgpt(store, session_id) || session_is_antigravity(store, session_id) {
        return owned_model_snapshot(store, session_id);
    }
    cursor_model_snapshot(bridge, session_id)
}

pub(crate) fn set_session_model_json(
    store: &Store,
    bridge: &LingerBridge,
    session_id: &str,
    model: &str,
    effort: &str,
    max_mode: bool,
    model_params: Option<&Value>,
) -> Result<Value, String> {
    crate::session_autonomy_runtime::guard_send(session_id,false)?;
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("缺少会话".into());
    }
    if session_is_grok_bot(store, session_id) {
        return Err("Grok Bot 的模型和档位在 Bot 里改".into());
    }
    if session_is_grok_cli(store, session_id) {
        return set_grok_session_model(store, session_id, model, effort);
    }
    if session_is_chatgpt(store, session_id) {
        if crate::platforms::chatgpt_native::is_silent(store, session_id) { return crate::platforms::chatgpt_native::set_model_options(store, session_id, model, effort, model_params); }
        return crate::platforms::chatgpt_desktop::set_model_options(store, session_id, model, effort, model_params);
    }
    if session_acp_spec(store, session_id).is_some() || session_is_chatgpt(store, session_id) || session_is_antigravity(store, session_id) {
        let result = set_owned_session_model(store, session_id, model, effort)?;
        if let Some(params) = model_params.filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty())) {
            apply_owned_session_params(store, session_id, params)?;
            return owned_model_snapshot(store, session_id);
        }
        return Ok(result);
    }
    apply_composer_model(
        bridge,
        session_id,
        model,
        max_mode,
        composer_model_params(model_params),
    )?;
    cursor_model_snapshot(bridge, session_id)
}

#[tauri::command(async)]
pub fn linger_get_session_model(
    session_id: String,
    store: State<Store>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd("linger_get_session_model", &format!("session={session_id}"));
    session_model_json(&store, &bridge, &session_id)
}

#[tauri::command(async)]
pub fn linger_set_session_model(
    session_id: String,
    model: Option<String>,
    effort: Option<String>,
    max_mode: Option<bool>,
    model_params: Option<Value>,
    defer_apply: Option<bool>,
    store: State<Store>,
    bridge: State<LingerBridge>,
) -> Result<Value, String> {
    log_cmd(
        "linger_set_session_model",
        &format!(
            "session={session_id} model={} effort={}",
            model.as_deref().unwrap_or(""),
            effort.as_deref().unwrap_or("")
        ),
    );
    if defer_apply == Some(true) && session_is_chatgpt(&store, &session_id) {
        crate::session_autonomy_runtime::guard_send(&session_id, false)?;
        crate::workflows::runtime::guard_send(&session_id)?;
        let model = model.as_deref().unwrap_or("");
        let effort = effort.as_deref().unwrap_or("");
        return if crate::platforms::chatgpt_native::is_silent(&store, &session_id) {
            crate::platforms::chatgpt_native::set_model_options_deferred(&store, &session_id, model, effort, model_params.as_ref(), true)
        } else {
            crate::platforms::chatgpt_desktop::save_model_options(&store, &session_id, model, effort, model_params.as_ref())
        };
    }
    set_session_model_json(
        &store,
        &bridge,
        &session_id,
        model.as_deref().unwrap_or(""),
        effort.as_deref().unwrap_or(""),
        max_mode.unwrap_or(false),
        model_params.as_ref(),
    )
}

#[tauri::command(async)]
pub fn linger_resolve_composer_decision(
    session_id: String,
    bubble_id: String,
    kind: String,
    action: String,
    answers: Option<Value>,
    bridge: State<LingerBridge>,
    store: State<Store>,
) -> Result<Value, String> {
    resolve_decision_json(&store,&bridge,&session_id,&bubble_id,&kind,&action,answers.as_ref())
}

pub fn resolve_decision_json(store:&Store,bridge:&LingerBridge,session_id:&str,bubble_id:&str,kind:&str,action:&str,answers:Option<&Value>) -> Result<Value,String> {
    resolve_decision_with_actor(store,bridge,session_id,bubble_id,kind,action,answers,false)
}
pub(crate) fn resolve_decision_with_actor(store:&Store,bridge:&LingerBridge,session_id:&str,bubble_id:&str,kind:&str,action:&str,answers:Option<&Value>,phone:bool)->Result<Value,String>{
    if action=="reconcile"&&bubble_id.starts_with("decision:"){return crate::platforms::decision_registry::reconcile(session_id,bubble_id,|raw,card|decision_status_raw(store,bridge,session_id,raw,card));}
    if !matches!(action,"accept"|"reject") || bubble_id.trim().is_empty() { return Err("无效决策操作".into()); }
    if bubble_id.starts_with("decision:") {
        return crate::platforms::decision_registry::dispatch(session_id,bubble_id,kind,action,answers,|original,card|resolve_decision_raw(store,bridge,session_id,original,kind,action,answers,phone,Some(card)));
    }
    if crate::platforms::decision_registry::requires_handles(){return Err("决策页面版本已过期，请刷新并重新核对当前卡片".into());}
    resolve_decision_raw(store,bridge,session_id,bubble_id,kind,action,answers,phone,None)
}
fn decision_status_raw(store:&Store,bridge:&LingerBridge,session:&str,raw:&str,card:&Value)->Result<Value,String>{
    if raw.starts_with("mcp-decision:"){return crate::wait::decision::status(session,raw);}
    if raw.starts_with("team:"){return crate::dev_teams::decisions::status(card);}
    if raw.starts_with("silent:"){return crate::platforms::chatgpt_native::decision_status(session,raw);}
    if session_is_chatgpt(store,session){return if raw.starts_with("async:")||!crate::platforms::chatgpt_native::is_silent(store,session){crate::platforms::chatgpt_decisions::decision_status(store,session,raw,card)}else{crate::platforms::chatgpt_native::decision_status(session,raw)};}
    if let Some(spec) = session_acp_spec(store, session) {
        let live = crate::platforms::acp_cli::runtime_for_session(spec, store, session)?.decision_live();
        return Ok(local_decision_status(&live, session, raw));
    }
    if session_is_grok_cli(store,session){return Ok(local_decision_status(&crate::platforms::grok::runtime_for_id(session).decision_live(),session,raw));}
    if raw.starts_with("desktop:"){return crate::platforms::desktop_decisions::decision_status(store,session,raw,card);}
    let composer=composer_id_of_session(session)?;let client=crate::autochat::session_resume::resolve_submit_client(bridge,&composer)?;
    bridge.send_command(&client,"composer.getDecisionStatus",json!({"composerId":composer,"bubbleId":raw}),Some(LIVE_COMMAND_TIMEOUT))
}
fn local_decision_status(live:&Value,session:&str,raw:&str)->Value{
    let row=&live[session];let pending=row["decisions"].as_array().into_iter().flatten().any(|c|c["bubbleId"]==raw)||row["pendingDecision"]["bubbleId"]==raw;
    json!({"state":if pending{"unknown"}else{"resolved"},"authoritative":!pending,"connected":pending})
}
fn resolve_decision_raw(store:&Store,bridge:&LingerBridge,session_id:&str,bubble_id:&str,kind:&str,action:&str,answers:Option<&Value>,phone:bool,card:Option<&Value>)->Result<Value,String>{
    crate::platforms::chatgpt_lifecycle::guard_cached(store, session_id)?;
    if bubble_id.starts_with("team:"){if action!="accept"{return Err("团队输入不支持拒绝".into())}return crate::dev_teams::decisions::resolve(session_id,bubble_id,answers,phone);}
    log_cmd(
        "linger_resolve_composer_decision",
        &format!("session={session_id} bubble={bubble_id} kind={kind} action={action}"),
    );
    if bubble_id.starts_with("mcp-decision:") {return crate::wait::decision::resolve(session_id,bubble_id,action,answers);}
    if bubble_id.starts_with("silent:"){return crate::platforms::chatgpt_native::resolve_decision(store,session_id,bubble_id,kind,action,answers);}
    if bubble_id.starts_with("async:") && session_is_chatgpt(store,session_id) {return crate::platforms::chatgpt_decisions::resolve_bound(store,session_id,bubble_id,kind,action,answers,card);}
    if session_is_chatgpt(store, session_id) {
        if crate::platforms::chatgpt_native::is_silent(store, session_id) { return crate::platforms::chatgpt_native::resolve_decision(store, session_id, bubble_id, kind, action, answers); }
        return crate::platforms::chatgpt_decisions::resolve_bound(store, session_id, bubble_id, kind, action, answers,card);
    }
    if let Some(spec) = session_acp_spec(store, session_id) {
        return crate::platforms::acp_cli::runtime_for_session(spec, store, session_id)?
            .resolve_decision(session_id, bubble_id, kind, action, answers);
    }
    if session_is_grok_cli(store,session_id) { return crate::platforms::grok::runtime_for_id(session_id).resolve_decision(session_id,bubble_id,kind,action,answers); }
    if bubble_id.starts_with("desktop:") { return crate::platforms::desktop_decisions::resolve_bound(store,session_id,bubble_id,kind,action,answers,card); }
    let composer_id = composer_id_of_session(&session_id)?;
    if bubble_id.trim().is_empty() {
        return Err("缺少 bubbleId".into());
    }
    let live=bridge.composer_live();
    let row=&live[&composer_id];
    let decision=row["decisions"].as_array().and_then(|cards|cards.iter().find(|c|c["bubbleId"]==bubble_id||c["sourceBubbleId"]==bubble_id)).unwrap_or(&row["pendingDecision"]);
    if (decision["bubbleId"] != bubble_id && decision["sourceBubbleId"] != bubble_id) || decision["kind"] != kind { return Err("决策已处理、类型不匹配或已过期".into()); }
    if action=="reject"&&decision["allowReject"]==false { return Err("此决策不支持拒绝".into()); }
    if kind=="ask_question"&&action=="accept" {
        for question in decision["questions"].as_array().into_iter().flatten() {
            let answer=answers.and_then(Value::as_array).and_then(|items|items.iter().find(|a|a["questionId"]==question["id"])).ok_or("请回答全部问题后再提交")?;
            let text=answer.get("freeformText").or_else(||answer.get("text")).and_then(Value::as_str).unwrap_or("").trim();
            let selected=answer.get("selectedOptionIds").or_else(||answer.get("selected")).and_then(Value::as_array);
            if text.is_empty()&&selected.map_or(true,Vec::is_empty) { return Err("请回答全部问题后再提交".into()); }
            if selected.is_some_and(|ids|ids.iter().any(|id|!question["options"].as_array().is_some_and(|options|options.iter().any(|option|option["id"]==*id)))) { return Err("无效答案选项".into()); }
        }
    }
    let client = crate::autochat::session_resume::resolve_submit_client(&bridge, &composer_id)?;
    let mut payload = json!({
        "composerId": composer_id,
        "bubbleId": bubble_id,
        "kind": kind,
        "action": action,
    });
    if let Some(answers) = answers {
        let mut normalized=answers.clone();
        if let Some(answers)=normalized.as_array_mut() { for answer in answers {
            if answer.get("freeformText").is_none() { if let Some(text)=answer.get("text").cloned() { answer["freeformText"]=text; } }
        }}
        payload["answers"] = normalized;
    }
    let result = bridge.send_command(
        &client,
        "composer.resolveDecision",
        payload,
        Some(LIVE_COMMAND_TIMEOUT),
    )?;
    if result.get("skipped").and_then(Value::as_str) == Some("stale") {
        return Err("决策已处理或已过期".into());
    }
    bridge.note_resolved(&composer_id, &bubble_id);
    request_state_push();
    Ok(json!({ "ok": true }))
}

#[tauri::command(async)]
pub fn cancel_wait(
    session_id: String,
    request_id: String,
    wait: State<WaitState>,
) -> Result<Value, String> {
    log_cmd(
        "cancel_wait",
        &format!("session={session_id} request={request_id}"),
    );
    wait.cancel(&session_id, &request_id, true);
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn clear_session_waits(session_id: String, wait: State<WaitState>) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(&session_id)?;
    log_cmd("clear_session_waits", &format!("session={session_id}"));
    wait.clear_session(&session_id, true);
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn clear_session_waits_local_only(
    session_id: String,
    wait: State<WaitState>,
) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(&session_id)?;
    log_cmd(
        "clear_session_waits_local_only",
        &format!("session={session_id}"),
    );
    wait.clear_session(&session_id, false);
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn update_queued_wait(
    session_id: String,
    request_id: String,
    new_msg: String,
    wait: State<WaitState>,
) -> Result<Value, String> {
    log_cmd(
        "update_queued_wait",
        &format!("session={session_id} request={request_id}"),
    );
    wait.update_message(&session_id, &request_id, new_msg);
    request_state_push();
    Ok(Value::Null)
}

/// 会话不存在时自动创建（原版会话由 MCP bridge 创建；Phase 1 以此为注入口）。
#[tauri::command(async)]
pub fn append_message(
    session_id: String,
    role: String,
    body: String,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd(
        "append_message",
        &format!("session={session_id} role={role}"),
    );
    store.op_append_message(&session_id, role, body, true)?;
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn update_settings(
    app: tauri::AppHandle,
    settings: Settings,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd("update_settings", "");
    // Keep settings-driven runtime refresh within the same boundary as account
    // activation; an old settings callback cannot reinstall the previous relay.
    let account_vault = app.try_state::<crate::account_vault::AccountVault>();
    let _account_operation = match &account_vault {
        Some(vault) => Some(vault.try_operation()?),
        None => None,
    };
    // 这些键任一变动才碰运行态。漏掉账号会话会让「登录了却不出站」，
    // 漏掉邮箱会让下一次整份保存把会话写空。`apply_from_settings` 只在比较为真时被调。
    let mobile_keys = |d: &crate::store::StoreData| {
        (
            d.settings.mobile_sync_enabled,
            d.settings.mobile_sync_port,
            d.settings.mobile_sync_token.clone(),
            d.settings.mobile_relay_url.clone(),
            d.settings.mobile_relay_secret.clone(),
            d.settings.mobile_account_email.clone(),
            d.settings.mobile_account_session.clone(),
        )
    };
    let before = store.read(mobile_keys);
    let mut settings = settings;
    let current = store.read(|d| d.settings.clone());
    settings.keep_signed_in_account(&current);
    settings.keep_busy_auto(&current);
    let disabling_mobile = current.mobile_sync_enabled && !settings.mobile_sync_enabled;
    if disabling_mobile {
        app.try_state::<crate::mobile::MobileState>()
            .ok_or_else(|| "mobile_outbox_runtime_unavailable".to_owned())?
            .configure_checked(false, current.mobile_sync_token.clone())?;
    }
    if let Err(error) = store.op_update_settings(settings) {
        // Restore the runtime from the still-authoritative old settings. The
        // already-durable queue cancellations remain cancelled, never queued.
        if disabling_mobile { crate::mobile::apply_from_settings(&app); }
        return Err(error);
    }
    let after = store.read(mobile_keys);
    // 手机同步的键有变动才碰运行态：开 → 起服务（缺 token 就生成并回写）、连中继，
    // 关 → 软停并断掉全部手机连接、停中继。其它设置的保存不该有网络副作用。
    if before != after {
        crate::mobile::apply_from_settings(&app);
    }
    request_state_push();
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn update_session_payload(
    session_id: String,
    payload: Option<SessionPayload>,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd("update_session_payload", &format!("session={session_id}"));
    store.op_update_session_payload(&session_id, payload)?;
    request_state_push();
    Ok(Value::Null)
}

/// 前端以返回值真假判断恢复成败（AppShell submitRestore）。
#[tauri::command(async)]
pub fn restore_session(id: String, store: State<Store>) -> Result<Value, String> {
    let _boundary = crate::session_list::removal_boundary()?;
    let ok = store.op_restore_session(&id)?;
    log_cmd("restore_session", &format!("id={id} ok={ok}"));
    if ok {
        request_state_push();
    }
    Ok(Value::Bool(ok))
}

#[tauri::command(async)]
pub fn list_deleted_sessions(store: State<Store>) -> Result<Value, String> {
    let d = store.snapshot();
    log_cmd(
        "list_deleted_sessions",
        &format!("n={}", d.sessions.deleted_sessions.len()),
    );
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    let generations = d.sessions.visible_recycle_versions(account.as_deref()).into_iter()
        .map(|(id, version)| (id.to_owned(), version))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut deleted = d.sessions.deleted_sessions;
    deleted.retain(|row| crate::session_list::visible(&row.session, account.as_deref()));
    for row in &mut deleted {
        row.session.extra.remove(crate::client_accounts::claude::SESSION_ACCOUNT);
        row.session.extra.remove(crate::client_accounts::claude::SESSION_CWD);
        row.session.extra.remove(crate::client_accounts::managed::SESSION_ACCOUNT);
        row.session.extra.remove(crate::client_accounts::managed::SESSION_CWD);
        if let Some(binding) = row.session.extra.get_mut(crate::platforms::chatgpt_native::ACCOUNT_BINDING) {
            *binding = json!({"id": binding["id"]});
            row.session.extra.remove("chatgptNativeRolloutPath");
        }
    }
    let rows = deleted.iter().map(|row| {
        let mut value = serde_json::to_value(row).map_err(|e| e.to_string())?;
        value["recycleGeneration"] = json!(generations.get(&row.session.id).copied().unwrap_or(0));
        Ok(value)
    }).collect::<Result<Vec<_>, String>>()?;
    Ok(json!(rows))
}

#[tauri::command(async)]
pub fn clear_deleted_sessions(
    expected: std::collections::BTreeMap<String, u64>,
    store: State<Store>,
) -> Result<Value, String> {
    log_cmd("clear_deleted_sessions", &format!("n={}", expected.len()));
    let _boundary = crate::session_list::removal_boundary()?;
    let account = crate::platforms::grok_bot::read_current_account_id();
    let ids = store.op_clear_deleted_exact(&expected, account.as_deref())?;
    request_state_push();
    Ok(json!({"clearedIds": ids}))
}

#[tauri::command(async)]
pub fn restore_deleted_session_exact(id: String, store: State<Store>) -> Result<Value, String> {
    let restored = crate::session_list::restore_exact(&store, &id)?;
    if restored { request_state_push(); }
    Ok(json!(restored))
}

#[tauri::command(async)]
pub fn session_link_states(ids: Vec<String>, store: State<Store>) -> Value {
    crate::session_list::links(&store, &ids.iter().map(String::as_str).collect())
}

/// 净室实现无 Electron 旧版遗留文件，恒 false / no-op。
#[tauri::command(async)]
pub fn has_legacy_session_json_files() -> Result<Value, String> {
    log_cmd("has_legacy_session_json_files", "");
    Ok(Value::Bool(false))
}

#[tauri::command(async)]
pub fn remove_legacy_session_json_files() -> Result<Value, String> {
    log_cmd("remove_legacy_session_json_files", "");
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_store(tag: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("linger-cmd-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        (Store::load(dir.clone()), dir)
    }

    #[test]
    fn scoped_recycle_preserves_session_when_native_stop_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_path_buf());
        let wait = WaitState::default();
        for id in ["grok-fixture", "claude-fixture", "kiro-fixture", "chatgpt-fixture"] {
            store.op_upsert_empty_session(id).unwrap();
            let ids = [id.to_owned()];
            let result = recycle_sessions_with(&store, &wait, Some(&ids), None, false,
                || None, |_| Err("fixture cancellation disconnected".into()));
            assert_eq!(result.err().as_deref(), Some("fixture cancellation disconnected"));
            assert!(store.read(|d| d.sessions.sessions.iter().any(|row| row.id == id)));
            assert!(!store.session_recycling(id));
        }
        assert!(store.read(|d| d.sessions.deleted_sessions.is_empty()));
    }

    #[test]
    fn mixed_session_list_recycle_waits_for_native_outside_global_locks() {
        let (store, dir) = temp_store("recycle-native-boundary");
        let wait = WaitState::default();
        let target = "chatgpt-test-delete";
        store.op_upsert_empty_session(target).unwrap();
        let writer = store.reserve_reply(target, Some(0)).unwrap();
        let ids = [target.to_owned()];
        let blocked = recycle_sessions_with(&store, &wait, Some(&ids), None, false, || None, |_| {
            panic!("must not stop a session with an admitted delivery")
        }).unwrap();
        assert_eq!(blocked.blocked.len(), 1);
        assert!(blocked.deleted_ids.is_empty());
        drop(writer);

        let result = recycle_sessions_with(&store, &wait, Some(&ids), None, false, || None, |id| {
            // A separate actor can take the dispatch lock during Stop.
            let (tx, rx) = std::sync::mpsc::channel();
            let actor = std::thread::spawn(move || {
                let _locks = crate::session_list::removal_boundary().unwrap();
                tx.send(()).unwrap();
            });
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            actor.join().unwrap();
            assert!(store.reserve_reply(id, Some(0)).is_err());
            assert!(store.reserve_reply("unrelated", Some(0)).is_ok());
            Ok(())
        }).unwrap();
        assert_eq!(result.deleted_ids, ids);
        assert_eq!(result.recycle_versions[target], 1);
        assert!(!store.session_recycling(target));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mixed_session_list_recycle_checks_grok_account_at_preflight_and_commit() {
        let (store, dir) = temp_store("recycle-account-range");
        let wait = WaitState::default();
        let a = "grokbot-active";
        let b = "grokbot-foreign";
        for id in [a, b] { store.op_upsert_empty_session(id).unwrap(); }
        store.mutate_sessions(|rows| {
            for row in &mut rows.sessions {
                row.extra.insert("botAccountId".into(), json!(if row.id == a { "active" } else { "foreign" }));
            }
        }).unwrap();
        let account = std::cell::Cell::new("active");
        let ids = [a.to_owned(), b.to_owned()];
        let failed = recycle_sessions_with(&store, &wait, Some(&ids), None, false, || Some(account.get().into()), |id| {
            assert_eq!(id, a);
            account.set("foreign");
            Ok(())
        });
        assert!(failed.is_err());
        assert!(store.knows_session(a) && store.knows_session(b));
        let result = recycle_sessions_with(&store, &wait, Some(&ids), None, false, || Some("active".into()), |id| {
            assert_eq!(id, a);
            Ok(())
        }).unwrap();
        assert_eq!(result.deleted_ids, [a]);
        assert!(store.knows_session(b));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn public_session_projection_omits_native_file_archive_without_losing_persistence() {
        let (store,dir)=temp_store("file-supplement-projection");let id="chatgpt-file-projection";
        store.op_upsert_empty_session(id).unwrap();
        store.mutate_sessions(|d|{let s=d.sessions.iter_mut().find(|s|s.id==id).unwrap();
            s.extra.insert("chatgptTransport".into(),json!("silent"));
            s.extra.insert("chatgptNativeFileChanges".into(),json!({"event":{"changes":[{"diff":"PRIVATE_ARCHIVE_ONLY"}]}}));}).unwrap();
        let restored=Store::load(dir.clone());restored.read(|d|{let session=d.sessions.sessions.iter().find(|s|s.id==id).unwrap();
            assert!(serde_json::to_value(session).unwrap()["chatgptNativeFileChanges"].is_object());
            let public=session_state_json(session);assert!(public.get("chatgptNativeFileChanges").is_none());
            assert_eq!(public["chatgptTransport"],"silent");assert!(!public.to_string().contains("PRIVATE_ARCHIVE_ONLY"));});
        let _=fs::remove_dir_all(dir);
    }

    #[test]
    fn public_session_projection_sends_native_image_bytes_only_in_the_message() {
        let (store, dir) = temp_store("native-receipt-projection");
        let id = "chatgpt-image-projection";
        let image = json!({"name": "shot.png", "mimeType": "image/png", "data": "QUJD"});
        let body = crate::wait::markdown_body_with_images("看这张", &[image.clone()]);
        store.op_append_message(id, "user".into(), body.clone(), true).unwrap();
        store.mutate_sessions(|data| {
            data.sessions[0].extra.insert("chatgptNativeReceipt".into(), json!({
                "status": "accepted", "deliveryId": "send-1", "images": [image.clone()],
            }));
        }).unwrap();

        Store::load(dir.clone()).read(|data| {
            let session = &data.sessions.sessions[0];
            let projected = session_state_json(session);
            assert_eq!(projected["messages"][0]["body"], body);
            assert_eq!(projected["chatgptNativeReceipt"], json!({
                "status": "accepted", "deliveryId": "send-1",
            }));
            assert_eq!(session.extra["chatgptNativeReceipt"]["images"][0], image);
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stop_close_selects_another_busy_session_and_preserves_history() {
        let (store, dir) = temp_store("stop-close-next");
        let wait = WaitState::default();
        let bridge = LingerBridge::default();
        for id in ["mcp-1-1", "mcp-1-2"] {
            store.op_upsert_empty_session(id).unwrap();
            wait.note_model_wait_open(id);
        }
        store.op_append_message("mcp-1-1", "assistant".into(), "保留记录".into(), false).unwrap();
        store.op_set_active(Some("mcp-1-1".into())).unwrap();

        stop_session_and_close(&store, &wait, &bridge, "mcp-1-1", None).unwrap();

        assert!(!wait.model_wait_pending("mcp-1-1"));
        assert!(wait.model_wait_pending("mcp-1-2"));
        store.read(|data| {
            assert_eq!(data.sessions.active_session_id.as_deref(), Some("mcp-1-2"));
            assert_eq!(data.sessions.sessions.len(), 2);
            assert!(data.sessions.deleted_sessions.is_empty());
            let stopped = data.sessions.sessions.iter().find(|session| session.id == "mcp-1-1").unwrap();
            assert_eq!(stopped.messages[0].body, "保留记录");
        });
        assert_eq!(Store::load(dir.clone()).snapshot().sessions.active_session_id.as_deref(), Some("mcp-1-2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_close_last_busy_session_leaves_no_active_view() {
        let (store, dir) = temp_store("stop-close-last");
        let wait = WaitState::default();
        store.op_upsert_empty_session("mcp-1-1").unwrap();
        wait.note_model_wait_open("mcp-1-1");

        stop_session_and_close(&store, &wait, &LingerBridge::default(), "mcp-1-1", None).unwrap();

        assert!(store.snapshot().sessions.active_session_id.is_none());
        assert!(store.knows_session("mcp-1-1"));
        assert!(Store::load(dir.clone()).snapshot().sessions.active_session_id.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_close_failure_and_background_stop_keep_the_current_view() {
        let (store, dir) = temp_store("stop-close-failed-background");
        let wait = WaitState::default();
        let failing = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store.op_upsert_empty_session(failing).unwrap();
        store.op_upsert_empty_session("mcp-1-2").unwrap();
        store.op_set_active(Some(failing.into())).unwrap();
        wait.start_replying_from_user(failing, failing);
        wait.note_model_wait_open("mcp-1-2");

        assert!(stop_session_and_close(&store, &wait, &LingerBridge::default(), failing, None).is_err());
        stop_session_and_close(&store, &wait, &LingerBridge::default(), "mcp-1-2", None).unwrap();

        assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some(failing));
        assert!(wait.is_replying(failing));
        assert!(!wait.model_wait_pending("mcp-1-2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_close_batch_only_closes_successfully_stopped_sessions() {
        let (store, dir) = temp_store("stop-close-batch");
        let wait = WaitState::default();
        let failing = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        for id in [failing, "mcp-1-1"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store.op_set_active(Some(failing.into())).unwrap();
        wait.start_replying_from_user(failing, failing);
        wait.note_model_wait_open("mcp-1-1");

        let result = stop_sessions_and_close(&store, &wait, &LingerBridge::default(), Vec::new(), None).unwrap();

        assert_eq!(result["stopped"].as_array().unwrap().len(), 1);
        assert_eq!(result["failed"][0]["sessionId"], failing);
        assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some(failing));
        assert!(store.knows_session("mcp-1-1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_mode_stays_on_the_catalog_id() {
        let (store, dir) = temp_store("claude-mode-raw");
        let sid = "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store.op_upsert_empty_session(sid).unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|item| item.id == sid)
                    .unwrap();
                session.extra.insert("platform".into(), json!("claude"));
                session.extra.insert(
                    "claudeModes".into(),
                    json!([{ "id": "default", "name": "默认" }]),
                );
            })
            .unwrap();
        let applied = set_owned_session_mode(&store, sid, "default").unwrap();
        assert_eq!(applied["mode"], "default");
        assert_eq!(applied["preferredMode"], "default");
        assert_ne!(applied["preferredMode"], "agent");
        store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|item| item.id == sid)
                .unwrap();
            assert_eq!(session.extra["preferredMode"], "default");
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_kiro_reply_without_a_wait_stays_queued_and_never_reaches_cursor() {
        let (store, dir) = temp_store("kiro-external-hold");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        let sid = "mcp-7-1";
        store.op_upsert_empty_session(sid).unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions.sessions.iter_mut().find(|s| s.id == sid).unwrap();
                session.extra.insert("platform".into(), json!("kiro"));
            })
            .unwrap();
        assert_eq!(session_acp_spec(&store, sid).map(|s| s.engine), Some("kiro"));
        // Cursor 兜底在没有在线窗口时会报错；这里拿到 false 说明进了 Kiro 分支。
        let held =
            resolve_or_resume_and_append(&store, &wait, &bridge, sid, "hi".into(), Vec::new())
                .unwrap();
        assert_eq!(held, Value::Bool(false));
        let phone = resolve_phone_reply(&store, &wait, &bridge, sid, "hi".into(), Vec::new()).unwrap();
        assert_eq!(phone, Value::Bool(false));
        store.read(|data| {
            let session = data.sessions.sessions.iter().find(|s| s.id == sid).unwrap();
            assert!(session.messages.is_empty(), "没投递时不写气泡");
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kiro_rejects_unsupported_modes_and_keeps_its_own_model_catalog() {
        let (store, dir) = temp_store("kiro-mode-raw");
        let sid = "kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store.op_upsert_empty_session(sid).unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions.sessions.iter_mut().find(|s| s.id == sid).unwrap();
                session.extra.insert("platform".into(), json!("kiro"));
                session.extra.insert("preferredMode".into(), json!("kept-mode"));
                session.extra.insert(
                    "kiroModels".into(),
                    json!([{ "id": "auto", "name": "Auto" }]),
                );
            })
            .unwrap();
        let error = set_owned_session_mode(&store, sid, "default").unwrap_err();
        assert!(error.contains("Kiro") && error.contains("没有可切换"), "{error}");
        store.read(|data| {
            let session = data.sessions.sessions.iter().find(|session| session.id == sid).unwrap();
            assert_eq!(session.extra["preferredMode"], "kept-mode", "rejecting a fake mode must preserve the stored choice");
        });
        let model = set_owned_session_model(&store, sid, "auto", "").unwrap();
        assert_eq!(model["engine"], "kiro");
        assert_eq!(model["model"], "auto");
        assert_eq!(model["models"][0]["id"], "auto");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clients_without_a_mode_catalog_reject_cursor_modes_without_changing_preferences() {
        let (store, dir) = temp_store("mode-capabilities-missing");
        for (platform, prefix, label) in [
            ("grok-bot", "grokbot-", "Grok Bot"),
            ("antigravity", "antigravity-", "Antigravity"),
            ("claude", "claude-", "Claude"),
        ] {
            let sid = format!("{prefix}missing-mode-catalog-fixture");
            store.op_upsert_empty_session(&sid).unwrap();
            store.mutate_sessions(|sessions| {
                let session = sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap();
                session.extra.insert("platform".into(), json!(platform));
                session.extra.insert("preferredMode".into(), json!("kept-mode"));
                session.extra.insert("preferredModel".into(), json!("kept-model"));
            }).unwrap();
            let before = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == sid).unwrap().extra.clone());

            let error = set_owned_session_mode(&store, &sid, "agent").unwrap_err();

            assert!(error.contains(label), "{platform} must return its own capability error: {error}");
            let after = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == sid).unwrap().extra.clone());
            assert_eq!(after, before, "unsupported mode must not silently persist a Cursor mode");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn create_acp_session_rejects_unknown_engines() {
        assert!(crate::platforms::acp_cli::spec_for_engine("kiro").is_some());
        assert!(crate::platforms::acp_cli::spec_for_engine("kiro-ide").is_some());
        assert!(crate::platforms::acp_cli::spec_for_engine("grok").is_none());
    }

    #[test]
    fn delete_grok_session_stops_the_round_without_a_cursor_window() {
        let (store, dir) = temp_store("delete-grok-stop");
        let wait = WaitState::default();
        let sid = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store.op_upsert_empty_session(sid).unwrap();
        wait.start_replying_from_user(sid, sid);
        assert!(wait.is_replying(sid));
        let (hit, _) = delete_session_and_waits(&store, &wait, sid).unwrap();
        assert!(hit);
        assert!(
            !wait.is_replying(sid),
            "Grok 删除必须先停回合，否则 ACP 还在生成"
        );
        store.read(|data| {
            assert!(
                data.sessions.sessions.iter().all(|s| s.id != sid),
                "会话应进回收站"
            );
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_create_prefs_remember_mode_and_model_without_a_live_session() {
        let (store, dir) = temp_store("grok-compose-prefs");
        store.op_upsert_empty_session("mcp-8-77").unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == "mcp-8-77")
                    .unwrap();
                session.extra.insert("platform".into(), json!("grok"));
                session.extra.insert(
                    "grokSessionId".into(),
                    json!("01a0ffff-ffff-ffff-ffff-ffffffffffff"),
                );
            })
            .unwrap();
        let catalog = grok_compose_catalog(fallback_grok_catalog());
        let model = catalog["model"].as_str().unwrap_or("").to_string();
        let effort = catalog["effort"].as_str().unwrap_or("").to_string();
        assert!(!model.is_empty());
        let mut created = json!({ "ok": true, "sessionId": "mcp-8-77", "engine": "grok" });
        apply_grok_create_prefs(&store, &mut created, Some("auto"), &model, &effort);
        assert_eq!(created["mode"], "auto");
        assert_eq!(created["model"], model);
        assert!(created.get("modeError").is_none());
        assert!(created.get("modelError").is_none());
        let saved = store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-8-77")
                .unwrap();
            (
                session
                    .extra
                    .get("preferredMode")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                session
                    .extra
                    .get("preferredModel")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        });
        assert_eq!(saved.0, "auto");
        assert_eq!(saved.1, model);
        let mut skipped = json!({ "ok": true, "sessionId": "mcp-8-77" });
        apply_grok_create_prefs(&store, &mut skipped, None, "", "");
        assert!(skipped.get("mode").is_none());
        assert!(skipped.get("model").is_none());
        let mut bad = json!({ "ok": true, "sessionId": "mcp-8-77" });
        apply_grok_create_prefs(&store, &mut bad, Some("nope"), "", "");
        assert!(bad["modeError"].as_str().unwrap_or("").contains("模式"));
        let mut nameless = json!({ "ok": true });
        apply_grok_create_prefs(&store, &mut nameless, Some("plan"), &model, &effort);
        assert!(nameless.get("mode").is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grok_compose_models_lists_a_choice() {
        let payload = grok_compose_catalog(vec![json!({"id":"fixture-model","label":"Native model","efforts":[{"id":"native-effort","label":"Native effort","default":true}]})]);
        assert_eq!(payload["ok"], true);
        assert!(payload["models"].as_array().map(|rows| !rows.is_empty()) == Some(true));
        assert!(!payload["model"].as_str().unwrap_or("").is_empty());
        assert_eq!(payload["effort"],"native-effort");
        let missing = grok_compose_catalog(Vec::new());
        assert_eq!(missing["ok"],false);
        assert_eq!(missing["models"],json!([]));
    }

    #[test]
    fn grok_model_switch_remembers_without_loading_the_live_session() {
        let (store, dir) = temp_store("grok-model");
        store.op_upsert_empty_session("mcp-8-41").unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == "mcp-8-41")
                    .unwrap();
                session.extra.insert("platform".into(), json!("grok"));
                session.extra.insert(
                    "grokSessionId".into(),
                    json!("01a0eeee-eeee-eeee-eeee-eeeeeeeeeeee"),
                );
            })
            .unwrap();
        let first = set_grok_session_model(&store, "mcp-8-41", "grok-4.7", "low").unwrap();
        assert_eq!(first["ok"], true);
        assert_eq!(first["engine"], "grok");
        assert_eq!(first["model"], "grok-4.7");
        assert_eq!(first["effort"], "low");
        assert_eq!(first["note"], NOTE_REMEMBER);
        assert!(crate::platforms::grok::global()
            .bound_acp("mcp-8-41")
            .is_none());
        let saved = store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-8-41")
                .unwrap();
            (
                session
                    .extra
                    .get("preferredModel")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                session
                    .extra
                    .get("preferredEffort")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        });
        assert_eq!(saved.0, "grok-4.7");
        assert_eq!(saved.1, "low");
        let again = set_grok_session_model(&store, "mcp-8-41", "grok-4.7", "low").unwrap();
        assert_eq!(again["effort"], "low");
        let snapped = set_grok_session_model(&store, "mcp-8-41", "grok-4.5", "xhigh").unwrap();
        assert_eq!(snapped["model"], "grok-4.5");
        assert_ne!(snapped["effort"], "xhigh");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn shown_grok_model_prefers_the_saved_choice() {
        let (saved_model, saved_effort) = shown_grok_model(
            "grok-4.7",
            "xhigh",
            Some(&("grok-4.5".into(), "low".into())),
            "grok-4.6",
            "medium",
        );
        assert_eq!(saved_model, "grok-4.6");
        assert_eq!(saved_effort, "medium");
        let (remembered, remembered_effort) = shown_grok_model(
            "grok-4.7",
            "xhigh",
            Some(&("grok-4.5".into(), "low".into())),
            "",
            "",
        );
        assert_eq!(remembered, "grok-4.5");
        assert_eq!(remembered_effort, "low");
        let (file_model, file_effort) = shown_grok_model("grok-4.7", "xhigh", None, "", "");
        assert_eq!(file_model, "grok-4.7");
        assert_eq!(file_effort, "xhigh");
    }

    #[test]
    fn grok_model_switch_writes_the_summary_and_shows_the_file() {
        let (store, dir) = temp_store("grok-model-file");
        let root = dir.join("sessions");
        let session_dir = root.join("encoded").join("sess-file");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(
            session_dir.join("summary.json"),
            "{\n  \"info\": {\"cwd\": \"C:\\\\proj\"},\n  \"keep_me\": \"yes\",\n  \"current_model_id\": \"grok-4.7\",\n  \"reasoning_effort\": \"xhigh\"\n}\n",
        )
        .unwrap();
        store.op_upsert_empty_session("mcp-8-42").unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == "mcp-8-42")
                    .unwrap();
                session.extra.insert("platform".into(), json!("grok"));
                session
                    .extra
                    .insert("grokSessionId".into(), json!("sess-file"));
                session
                    .extra
                    .insert("preferredModel".into(), json!("grok-4.6"));
                session.extra.insert("preferredEffort".into(), json!("low"));
            })
            .unwrap();
        crate::platforms::grok::global().remember_model("mcp-8-42", "grok-4.5", "medium");
        let shown = grok_model_snapshot_in(&store, "mcp-8-42", Some(&root)).unwrap();
        assert_eq!(shown["model"], "grok-4.6");
        assert_eq!(shown["effort"], "low");
        assert_eq!(shown["note"], "从 Linger 接着发时按这个模型和档位。");
        let switched =
            set_grok_session_model_in(&store, "mcp-8-42", "grok-4.5", "xhigh", Some(&root))
                .unwrap();
        assert_eq!(switched["model"], "grok-4.5");
        assert_ne!(switched["effort"], "xhigh");
        assert_eq!(switched["note"], NOTE_FILE_WROTE);
        assert!(crate::platforms::grok::global()
            .bound_acp("mcp-8-42")
            .is_none());
        let text = fs::read_to_string(session_dir.join("summary.json")).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["current_model_id"], switched["model"]);
        assert_eq!(value["reasoning_effort"], switched["effort"]);
        assert_eq!(value["keep_me"], "yes");
        assert_eq!(value["info"]["cwd"], "C:\\proj");
        let again = grok_model_snapshot_in(&store, "mcp-8-42", Some(&root)).unwrap();
        assert_eq!(again["model"], value["current_model_id"]);
        assert_eq!(again["effort"], value["reasoning_effort"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn grok_mode_switch_remembers_without_loading_the_live_session() {
        let (store, dir) = temp_store("grok-mode");
        store.op_upsert_empty_session("mcp-9-9").unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == "mcp-9-9")
                    .unwrap();
                session.extra.insert("platform".into(), json!("grok"));
                session.extra.insert(
                    "grokSessionId".into(),
                    json!("01a0eeee-eeee-eeee-eeee-eeeeeeeeeeee"),
                );
            })
            .unwrap();
        assert!(crate::platforms::grok::global()
            .bound_acp("mcp-9-9")
            .is_none());
        let plan = set_grok_session_mode(&store, "mcp-9-9", "plan").unwrap();
        assert_eq!(plan["ok"], true);
        assert_eq!(plan["engine"], "grok");
        assert_eq!(plan["mode"], "plan");
        assert_eq!(plan["unifiedMode"], "plan");
        let saved = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-9-9")
                .unwrap()
                .extra
                .get("preferredMode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        });
        assert_eq!(saved, "plan");
        let mapped = set_grok_session_mode(&store, "mcp-9-9", "ask").unwrap();
        assert_eq!(mapped["mode"], "default");
        let agent = set_grok_session_mode(&store, "mcp-9-9", "agent").unwrap();
        assert_eq!(agent["mode"], "bypassPermissions");
        let err = set_grok_session_mode(&store, "mcp-9-9", "nope").unwrap_err();
        assert!(err.contains("没有这个 Grok 模式"), "{err}");
        let kept = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-9-9")
                .unwrap()
                .extra
                .get("preferredMode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        });
        assert_eq!(kept, "bypassPermissions");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_state_json_matches_contract_shape() {
        let (store, dir) = temp_store("state");
        store
            .op_append_message("s1", "user".into(), "hi".into(), true)
            .unwrap();

        let v = app_state_json(&store, None, None);
        assert!(v["sessions"].is_array());
        assert_eq!(v["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(v["activeSessionId"], "s1");
        assert_eq!(v["activeRevision"], store.read(|d| d.sessions.active_revision));
        assert_eq!(v["bridgeConnected"], false);
        assert!(v.get("bridgePortOwned").is_none());
        assert!(v.get("bridgePortHolder").is_none());
        assert!(v["waitSnapshot"].is_null());
        assert!(v.get("composerLive").is_none());
        // settings 全 34 键在 store 层测试覆盖，此处抽查 camelCase
        assert!(v["settings"]["autoRenew"].is_boolean());
        // Session 契约键
        let s = &v["sessions"][0];
        for k in ["id", "title", "pinned", "pin_origin", "payload", "messages"] {
            assert!(s.get(k).is_some(), "missing session key {k}");
        }
        let m = &s["messages"][0];
        for k in ["id", "role", "ts", "body"] {
            assert!(m.get(k).is_some(), "missing message key {k}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_session_workspaces_skips_empty_and_keeps_source() {
        let (store, dir) = temp_store("ws-list");
        store
            .op_append_message("s-auth", "user".into(), "hi".into(), true)
            .unwrap();
        store
            .op_restamp_workspace("s-auth", "C:/lcc/workspace/linger")
            .unwrap();
        store
            .op_append_message("s-bare", "user".into(), "yo".into(), true)
            .unwrap();
        let rows = list_session_workspaces_json(&store);
        let rows = rows.as_array().expect("array");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["id"], "s-auth");
        assert_eq!(rows[0]["workspace"], "C:/lcc/workspace/linger");
        assert_eq!(rows[0]["workspaceSource"], "authoritative");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 投递前的最后一道闸：会话属于 A 项目、等待却来自 B 项目时，宁可让用户看见一条
    /// 错误，也不能把回复静默投进另一个项目的对话。
    #[test]
    fn submitting_a_reply_across_workspaces_is_refused() {
        use crate::wait::{WaitRequest, WaitState};

        fn request(request_id: &str, session_id: &str) -> WaitRequest {
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: request_id.into(),
                session_id: session_id.into(),
                composer_id: None,
                message: "问题".into(),
                prompt: "问题".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            }
        }

        let (store, dir) = temp_store("cross-workspace");
        let wait = WaitState::default();
        store
            .op_append_message("s-alpha", "assistant".into(), "问题".into(), true)
            .unwrap();
        assert!(store.op_stamp_workspace("s-alpha", "C:/ws/alpha").unwrap());

        // 等待挂在一条报着 beta 的连接上——会话号被另一个项目捡走时就是这个形状。
        wait.register_connection("c-beta".into(), None, None);
        wait.update_connection(
            "c-beta",
            Some("C:/ws/beta".into()),
            Some(1),
            Some("C:/ws/beta".into()),
        );
        wait.enqueue_in_workspace(
            request("r1", "s-alpha"),
            Some("c-beta".into()),
            None,
            Some("C:/ws/beta".into()),
        );

        let refused = resolve_and_append(&store, &wait, "s-alpha", "回复".into(), Vec::new())
            .expect_err("跨项目投递必须被拒");
        assert!(
            refused.contains("C:/ws/alpha") && refused.contains("C:/ws/beta"),
            "报错要说清两边分别是谁: {refused}"
        );
        assert!(
            wait.has_pending_for_session("s-alpha"),
            "被拒不等于把等待丢掉"
        );
        assert_eq!(
            store.snapshot().sessions.sessions[0].messages.len(),
            1,
            "被拒时不该把用户这条回复落进别人的会话"
        );

        // 同一个项目的连接照常投递。
        wait.clear_session("s-alpha", false);
        wait.register_connection("c-alpha".into(), None, None);
        wait.update_connection(
            "c-alpha",
            Some("C:/ws/alpha".into()),
            Some(2),
            Some("C:/ws/alpha".into()),
        );
        wait.enqueue_in_workspace(
            request("r2", "s-alpha"),
            Some("c-alpha".into()),
            None,
            Some("C:/ws/alpha".into()),
        );
        assert_eq!(
            resolve_and_append(&store, &wait, "s-alpha", "回复".into(), Vec::new()).unwrap(),
            Value::Bool(true)
        );

        // 权威归属（按对话反查）与连接报的进程级 cwd 不同时，投递不能被拦：
        // 落盘盖章用的就是这个值，两边同源才不会把真回复判成串项目。
        wait.clear_session("s-alpha", false);
        wait.enqueue_in_workspace(
            request("r3", "s-alpha"),
            Some("c-beta".into()),
            None,
            Some("C:/ws/alpha".into()),
        );
        assert_eq!(
            resolve_and_append(&store, &wait, "s-alpha", "回复".into(), Vec::new()).unwrap(),
            Value::Bool(true)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 身份晚到：会话已被 restamp 到 composer 仓库，等待条目还留着入队时的 cwd。
    /// composer UUID 上这不是串台，投递必须放行。
    #[test]
    fn submitting_to_a_composer_session_ignores_stale_wait_workspace() {
        use crate::wait::{WaitRequest, WaitState};

        let (store, dir) = temp_store("stale-wait-ws");
        let wait = WaitState::default();
        let session = "50cf00a5-a7e4-4a29-be3f-d868dec1b924";
        store
            .op_append_message(session, "assistant".into(), "问题".into(), true)
            .unwrap();
        assert!(store
            .op_stamp_workspace(session, "E:/lcc/github-workspace/any-auto-register")
            .unwrap());
        wait.enqueue_in_workspace(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-stale".into(),
                session_id: session.into(),
                composer_id: Some(session.into()),
                message: "问题".into(),
                prompt: "问题".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
            Some("C:/lcc/workspace/empty/linger".into()),
        );

        assert_eq!(
            resolve_and_append(&store, &wait, session, "有没有后门".into(), Vec::new()).unwrap(),
            Value::Bool(true)
        );
        assert!(!wait.has_pending_for_session(session), "放行后等待应被摘掉");

        let _ = fs::remove_dir_all(&dir);
    }

    /// leftover 纠正过的 mcp 号是权威章：等待还挂着进程级闲鱼路径时，用户回复必须能发出去。
    #[test]
    fn submitting_to_an_authoritative_mcp_session_ignores_stale_wait_workspace() {
        use crate::wait::{WaitRequest, WaitState};

        let (store, dir) = temp_store("auth-mcp-stale-wait");
        let wait = WaitState::default();
        let session = "mcp-19756-7";
        store
            .op_append_message(session, "assistant".into(), "问题".into(), true)
            .unwrap();
        assert!(store
            .op_restamp_workspace(session, "C:/lcc/workspace/empty/linger")
            .unwrap());
        wait.enqueue_in_workspace(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-mcp".into(),
                session_id: session.into(),
                composer_id: None,
                message: "问题".into(),
                prompt: "问题".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
            Some("C:/lcc/workspace/xianyu-automatic-delivery".into()),
        );

        assert_eq!(
            resolve_and_append(&store, &wait, session, "继续".into(), Vec::new()).unwrap(),
            Value::Bool(true)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 取证的窄查询与全量必须给出**同一个答案**，而代价不能跟着库的大小走。
    ///
    /// 重试驱动每个任务一条线程、每半秒问一次「这个 composer 答完了没有」。走全量的话，
    /// 一批 50 个任务就是每秒上百次把整库拼成一棵 Value 再扔掉，只为读其中一条会话。
    #[test]
    fn composer_evidence_state_answers_the_same_but_only_carries_one_session() {
        use crate::autochat::decide::linger_session_success_evidence;
        use crate::wait::{WaitRequest, WaitState};

        let (store, dir) = temp_store("evidence");
        let wait = WaitState::default();

        // 一堆与本次取证无关的会话，外加要找的那一条。
        for i in 0..50 {
            store
                .op_append_message(
                    &format!("win:other-{i}"),
                    "assistant".into(),
                    "无关".into(),
                    true,
                )
                .unwrap();
        }
        store
            .op_append_message("win:cmp-7", "assistant".into(), "答完了".into(), true)
            .unwrap();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r1".into(),
                session_id: "win:cmp-7".into(),
                composer_id: Some("cmp-7".into()),
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
        );

        let narrow = composer_evidence_state(&store, Some(&wait), "cmp-7");
        let full = app_state_json(&store, Some(&wait), None);

        // 一、答案逐字相同——窄查询不是「差不多」，是同一个判据下的同一条会话。
        for baseline in [None, Some(0), Some(1)] {
            assert_eq!(
                linger_session_success_evidence(&narrow, "cmp-7", baseline),
                linger_session_success_evidence(&full, "cmp-7", baseline),
                "baseline={baseline:?}"
            );
        }
        assert!(linger_session_success_evidence(&narrow, "cmp-7", None).is_some());

        // 二、别的会话一条都不许带进来。这条红了就说明又在按库的大小收费。
        let carried = narrow["sessions"].as_array().expect("sessions");
        assert_eq!(carried.len(), 1, "只该带这一个 composer 的会话");
        assert_eq!(carried[0]["id"], "win:cmp-7");
        assert_eq!(
            full["sessions"].as_array().unwrap().len(),
            51,
            "对照组：全量确实把整库都带上了"
        );

        // 三、认不出的 composer 一条都不带，答案照样是「没答完」。
        let miss = composer_evidence_state(&store, Some(&wait), "cmp-nobody");
        assert!(miss["sessions"].as_array().expect("sessions").is_empty());
        assert_eq!(
            linger_session_success_evidence(&miss, "cmp-nobody", None),
            linger_session_success_evidence(&full, "cmp-nobody", None)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 量一下窄查询到底省了多少。**这是测量不是断言**——它一条 assert 都没有，
    /// 守住行为的是上面那条结构断言。留着是为了让「快了多少」可复现，而不是听人形容。
    ///
    /// 跑法（`--exact` 比的是完整模块路径，只写半截会被判成不匹配、跑出「0 passed」）：
    ///
    /// ```text
    /// cargo test --release -p linger --bin linger \
    ///   commands::data::tests::measure_evidence_cost \
    ///   -- --ignored --exact --nocapture
    /// ```
    ///
    /// 本机 80 会话 × 40 消息（约 1.4 MB 库）实测：
    /// 全量 **7.60 ms / 1478 KB**，窄查询 **45.7 µs / 18 KB**。
    #[test]
    #[ignore = "一次性测量，不是断言"]
    fn measure_evidence_cost() {
        use crate::wait::WaitState;
        let (store, dir) = temp_store("measure");
        let wait = WaitState::default();
        for i in 0..80 {
            for m in 0..40 {
                store
                    .op_append_message(
                        &format!("win:cmp-{i}"),
                        if m % 2 == 0 {
                            "user".to_string()
                        } else {
                            "assistant".to_string()
                        },
                        "一段大致相当于真实消息长度的正文，够长到能反映出序列化的实际代价。"
                            .repeat(4),
                        true,
                    )
                    .unwrap();
            }
        }
        fn time(label: &str, f: impl Fn() -> Value) {
            let rounds = 200;
            let bytes = serde_json::to_string(&f()).unwrap().len();
            let started = std::time::Instant::now();
            for _ in 0..rounds {
                std::hint::black_box(f());
            }
            eprintln!(
                "{label}: {:?}/次, 载荷 {} KB",
                started.elapsed() / rounds,
                bytes / 1024
            );
        }
        time("全量 app_state_json", || {
            app_state_json(&store, Some(&wait), None)
        });
        time("窄查询 composer_evidence_state", || {
            composer_evidence_state(&store, Some(&wait), "cmp-40")
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn submit_reply_returns_bool_and_only_appends_on_hit() {
        use crate::wait::WaitRequest;

        let (store, dir) = temp_store("reply");
        let wait = WaitState::default();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r1".into(),
                session_id: "s1".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
        );

        // 命中 wait -> true（前端据此清草稿），消息落盘。
        let hit = resolve_and_append(&store, &wait, "s1", "answer".into(), Vec::new()).unwrap();
        assert_eq!(hit, Value::Bool(true));
        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == "s1")
            .expect("session created");
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].body, "answer");

        // 队列已空 -> false，且不再追加消息（否则用户重试会重复）。
        let miss = resolve_and_append(&store, &wait, "s1", "again".into(), Vec::new()).unwrap();
        assert_eq!(miss, Value::Bool(false));
        assert_eq!(
            store
                .snapshot()
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "s1")
                .unwrap()
                .messages
                .len(),
            1
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_grok_cli_send_stays_on_the_same_session_and_does_not_double_append() {
        use crate::wait::WaitRequest;

        let (store, dir) = temp_store("grok-offline-send");
        let wait = WaitState::default();
        store.op_upsert_empty_session("mcp-9-1").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        let queued =
            queue_offline_grok_cli_reply(&store, &wait, "mcp-9-1", "继续这一条".into(), Vec::new())
                .unwrap();
        assert_eq!(queued, Value::Bool(true));
        assert!(wait.has_resume("mcp-9-1"));
        store.read(|data| {
            assert_eq!(data.sessions.sessions[0].id, "mcp-9-1");
            assert_eq!(data.sessions.sessions[0].messages.len(), 1);
        });
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r1".into(),
                session_id: "mcp-9-1".into(),
                composer_id: None,
                message: "上一句".into(),
                prompt: "上一句".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
        );
        assert!(deliver_stashed_resume_to_wait(&store, &wait, "mcp-9-1"));
        store.read(|data| {
            let messages = &data.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1, "接回不该再写一条用户气泡");
            assert_eq!(messages[0].role, "user");
            assert_eq!(messages[0].body, "继续这一条");
        });
        let _ = fs::remove_dir_all(&dir);
    }

    const RESUME_UUID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn resume_wait(session: &str) -> crate::wait::WaitRequest {
        crate::wait::WaitRequest {
            execution_report: None,
            decision: None,
            request_id: "r1".into(),
            session_id: session.into(),
            composer_id: Some(session.into()),
            message: "ask".into(),
            prompt: "ask".into(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn resume_with_a_wait_only_resolves() {
        use std::cell::Cell;
        let (store, dir) = temp_store("resume-wait");
        let wait = WaitState::default();
        wait.enqueue(resume_wait(RESUME_UUID), None, None);
        let kicked = Cell::new(0usize);
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "answer".into(),
            Vec::new(),
            |_| panic!("有 wait 不该去问 Cursor"),
            |_, _, _| {
                kicked.set(kicked.get() + 1);
                Ok(json!({}))
            },
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        assert_eq!(kicked.get(), 0);
        assert_eq!(
            store
                .snapshot()
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == RESUME_UUID)
                .unwrap()
                .messages[0]
                .body,
            "answer"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_while_replying_returns_false() {
        let (store, dir) = temp_store("resume-replying");
        let wait = WaitState::default();
        wait.start_replying_from_user(RESUME_UUID, RESUME_UUID);
        let miss = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "再来".into(),
            Vec::new(),
            |_| panic!("回复中不该 probe"),
            |_, _, _| panic!("回复中不该 submit"),
        )
        .unwrap();
        assert_eq!(miss, Value::Bool(false));
        assert!(store.snapshot().sessions.sessions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_legacy_mcp_id_returns_false() {
        let (store, dir) = temp_store("resume-mcp");
        let wait = WaitState::default();
        let miss = resolve_or_resume_with(
            &store,
            &wait,
            "mcp-1-1",
            "继续".into(),
            Vec::new(),
            |_| panic!("老号不该 probe"),
            |_, _, _| panic!("老号不该 submit"),
        )
        .unwrap();
        assert_eq!(miss, Value::Bool(false));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_session_does_not_kick_cursor() {
        let (store, dir) = temp_store("resume-grok");
        let wait = WaitState::default();
        let err = resolve_or_resume_with(
            &store,
            &wait,
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "你好".into(),
            Vec::new(),
            |_| panic!("grok- 不该 probe Cursor"),
            |_, _, _| panic!("grok- 不该 composer.submit"),
        )
        .unwrap_err();
        assert_eq!(err, crate::platforms::GROK_NOT_WIRED);
        assert!(store.snapshot().sessions.sessions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn composer_id_of_grok_session_is_not_a_cursor_composer() {
        let err = composer_id_of_session("grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap_err();
        assert_eq!(err, crate::platforms::GROK_NOT_WIRED);
        assert_eq!(composer_id_of_session(RESUME_UUID).unwrap(), RESUME_UUID);
    }

    #[test]
    fn resume_with_images_kicks_and_embeds_markdown() {
        use std::cell::RefCell;
        let (store, dir) = temp_store("resume-img-ok");
        let wait = WaitState::default();
        let kicked = RefCell::new(None::<(String, String, Vec<Value>)>);
        let images = vec![json!({"name": "a.png", "mimeType": "image/png", "data": "QUJD"})];
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "看图".into(),
            images,
            |_| Ok(Some(false)),
            |composer_id, text, imgs| {
                *kicked.borrow_mut() =
                    Some((composer_id.to_string(), text.to_string(), imgs.to_vec()));
                Ok(json!({}))
            },
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        let (cid, text, imgs) = kicked.into_inner().expect("kick");
        assert_eq!(cid, RESUME_UUID);
        assert_eq!(text, "看图", "submit 文本仍是原文，不拼 markdown");
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0]["data"], "QUJD");
        assert!(wait.is_replying(RESUME_UUID));
        let body = store
            .snapshot()
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == RESUME_UUID)
            .expect("落盘")
            .messages[0]
            .body
            .clone();
        assert!(
            body.contains("![a.png](data:image/png;base64,QUJD)"),
            "{body}"
        );
        assert!(body.contains("看图"), "{body}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_with_a_wait_and_images_only_resolves() {
        use std::cell::Cell;
        let (store, dir) = temp_store("resume-wait-img");
        let wait = WaitState::default();
        wait.enqueue(resume_wait(RESUME_UUID), None, None);
        let kicked = Cell::new(0usize);
        let images = vec![json!({"name": "a.png", "mimeType": "image/png", "data": "QUJD"})];
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "看图".into(),
            images,
            |_| panic!("有 wait 不该去问 Cursor"),
            |_, _, _| {
                kicked.set(kicked.get() + 1);
                Ok(json!({}))
            },
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        assert_eq!(kicked.get(), 0);
        let body = store
            .snapshot()
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == RESUME_UUID)
            .expect("落盘")
            .messages[0]
            .body
            .clone();
        assert!(
            body.contains("![a.png](data:image/png;base64,QUJD)"),
            "{body}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_rolls_back_when_image_kick_fails() {
        let (store, dir) = temp_store("resume-img-kick-fail");
        let wait = WaitState::default();
        let err = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "看图".into(),
            vec![json!({"name": "a.png", "mimeType": "image/png", "data": "QUJD"})],
            |_| Ok(Some(false)),
            |_, _, _| Err("唤起失败：boom".into()),
        )
        .unwrap_err();
        assert!(err.contains("唤起失败"), "{err}");
        assert!(
            !wait.is_replying(RESUME_UUID),
            "kick 失败必须撤掉回复中，不能卡到天花板"
        );
        assert!(store.snapshot().sessions.sessions.is_empty(), "失败不落盘");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_when_cursor_is_running_queues() {
        let (store, dir) = temp_store("resume-running");
        let wait = WaitState::default();
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(true)),
            |_, _, _| panic!("对面在跑不该 submit"),
        )
        .unwrap();
        assert_eq!(
            hit,
            Value::Bool(true),
            "stash 成功要清草稿，不能 toast 失败"
        );
        assert!(wait.is_replying(RESUME_UUID));
        assert!(wait.has_resume(RESUME_UUID), "正文必须还在内存里等对面停");
        assert!(
            store.snapshot().sessions.sessions.is_empty(),
            "stash 期间不落盘"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_stash_flushes_on_probe_false() {
        use std::cell::RefCell;
        let (store, dir) = temp_store("resume-stash-flush");
        let wait = WaitState::default();
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(true)),
            |_, _, _| panic!("对面在跑不该 submit"),
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        let kicked = RefCell::new(None::<(String, String)>);
        let flushed = flush_stashed_resume_with(&store, &wait, RESUME_UUID, |cid, text, imgs| {
            *kicked.borrow_mut() = Some((cid.to_string(), text.to_string()));
            assert!(imgs.is_empty());
            Ok(json!({ "ok": true }))
        })
        .unwrap();
        assert!(flushed);
        let (cid, text) = kicked.into_inner().expect("kick");
        assert_eq!(cid, RESUME_UUID);
        assert_eq!(text, "继续");
        assert!(!wait.has_resume(RESUME_UUID));
        assert!(wait.is_replying(RESUME_UUID), "kick 成功后仍是回复中");
        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == RESUME_UUID)
            .expect("落盘");
        assert_eq!(session.messages[0].body, "继续");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_stash_kick_fail_clears_and_does_not_persist() {
        let (store, dir) = temp_store("resume-stash-kick-fail");
        let wait = WaitState::default();
        resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(true)),
            |_, _, _| panic!("对面在跑不该 submit"),
        )
        .unwrap();
        let err = flush_stashed_resume_with(&store, &wait, RESUME_UUID, |_, _, _| {
            Err("唤起失败：boom".into())
        })
        .unwrap_err();
        assert!(err.contains("唤起失败"), "{err}");
        assert!(
            !wait.has_resume(RESUME_UUID),
            "失败清 stash，避免轮询死循环"
        );
        assert!(!wait.is_replying(RESUME_UUID));
        assert!(store.snapshot().sessions.sessions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_generating_without_composer_running_kicks() {
        use std::cell::Cell;
        let (store, dir) = temp_store("resume-generating-only");
        let wait = WaitState::default();
        let kicked = Cell::new(0usize);
        let hint = crate::bridge::resume_running_hint(&json!({ "lingerIsGenerating": true }));
        assert_eq!(hint, Some(false));
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(hint),
            |_, text, _| {
                kicked.set(kicked.get() + 1);
                assert_eq!(text, "继续");
                Ok(json!({}))
            },
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        assert_eq!(kicked.get(), 1, "只有 generating 残留必须立刻 kick");
        assert!(!wait.has_resume(RESUME_UUID));
        assert!(wait.is_replying(RESUME_UUID));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_stash_delivers_into_landed_wait() {
        let (store, dir) = temp_store("resume-stash-wait");
        let wait = WaitState::default();
        resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(true)),
            |_, _, _| panic!("对面在跑不该 submit"),
        )
        .unwrap();
        wait.enqueue(resume_wait(RESUME_UUID), None, None);
        assert!(deliver_stashed_resume_to_wait(&store, &wait, RESUME_UUID));
        assert!(!wait.has_resume(RESUME_UUID));
        assert!(wait.pending_request_ids(RESUME_UUID).is_empty());
        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == RESUME_UUID)
            .expect("落盘");
        assert_eq!(session.messages[0].body, "继续");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_when_running_is_unknown_errors() {
        let (store, dir) = temp_store("resume-unknown");
        let wait = WaitState::default();
        let err = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(None),
            |_, _, _| panic!("问不到不该 submit"),
        )
        .unwrap_err();
        assert!(err.contains("问不到"), "{err}");
        assert!(!wait.is_replying(RESUME_UUID));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_rolls_back_replying_when_kick_fails() {
        let (store, dir) = temp_store("resume-kick-fail");
        let wait = WaitState::default();
        let err = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(false)),
            |_, _, _| Err("唤起失败：boom".into()),
        )
        .unwrap_err();
        assert!(err.contains("唤起失败"), "{err}");
        assert!(
            !wait.is_replying(RESUME_UUID),
            "kick 失败必须撤掉回复中，不能卡到天花板"
        );
        assert!(store.snapshot().sessions.sessions.is_empty(), "失败不落盘");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_appends_after_a_successful_kick() {
        let (store, dir) = temp_store("resume-ok");
        let wait = WaitState::default();
        let hit = resolve_or_resume_with(
            &store,
            &wait,
            RESUME_UUID,
            "继续".into(),
            Vec::new(),
            |_| Ok(Some(false)),
            |_, text, imgs| {
                assert_eq!(text, "继续");
                assert!(imgs.is_empty());
                Ok(json!({ "ok": true }))
            },
        )
        .unwrap();
        assert_eq!(hit, Value::Bool(true));
        assert!(wait.is_replying(RESUME_UUID));
        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == RESUME_UUID)
            .expect("落盘");
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "user");
        assert_eq!(session.messages[0].body, "继续");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 发图：气泡看的是 `Message.body`，图要编进去；模型通道拿的仍是原始 text + images。
    /// 这是 2026-08-14 那份计划漏掉的一半——助手侧早就这么落盘了，用户侧一直只写文字。
    #[test]
    fn submit_with_images_stores_markdown_but_forwards_raw_payload() {
        use crate::wait::{BridgeReply, WaitRequest};
        use std::sync::mpsc;

        let (store, dir) = temp_store("reply-images");
        let wait = WaitState::default();
        let (tx, rx) = mpsc::channel();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r1".into(),
                session_id: "s1".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: None,
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            Some(tx),
        );

        let images = vec![json!({
            "name": "shot.png",
            "mimeType": "image/png",
            "data": "QUJD"
        })];
        assert_eq!(
            resolve_and_append(&store, &wait, "s1", "看这张".into(), images).unwrap(),
            Value::Bool(true)
        );

        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == "s1")
            .expect("session created");
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "user");
        assert_eq!(
            session.messages[0].body, "![shot.png](data:image/png;base64,QUJD)\n\n看这张",
            "用户气泡渲染 body，图必须以 markdown data URL 编进去"
        );

        match rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id,
                session_id,
                text,
                images,
            }) => {
                assert_eq!(request_id, "r1");
                assert_eq!(session_id, "s1");
                assert_eq!(text, "看这张", "模型侧拿的是原始正文，不是 markdown");
                assert_eq!(images.len(), 1, "图仍按 image 块原样回传");
                assert_eq!(images[0]["data"], "QUJD");
            }
            other => panic!("bridge 应收到 Resolve，实际 {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_terminal_send_without_a_workspace_does_not_append() {
        let (store, dir) = temp_store("grok-terminal-no-ws");
        let wait = WaitState::default();
        store.op_upsert_empty_session("mcp-8-1").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        let err = deliver_grok_terminal_reply(&store, &wait, "mcp-8-1", "hi".into(), Vec::new())
            .unwrap_err();
        assert!(err.contains("工作区"), "{err}");
        store.read(|data| {
            assert!(data.sessions.sessions[0].messages.is_empty());
        });
        assert!(!wait.is_replying("mcp-8-1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_terminal_send_with_no_matching_process_keeps_the_transcript() {
        let (store, dir) = temp_store("grok-terminal-miss");
        let wait = WaitState::default();
        store.op_upsert_empty_session("mcp-8-2").unwrap();
        store
            .op_restamp_workspace("mcp-8-2", "C:/linger-no-such-workspace-xyz")
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        let err = deliver_grok_terminal_reply(&store, &wait, "mcp-8-2", "hi".into(), Vec::new())
            .unwrap_err();
        assert!(err.contains("没有找到"), "{err}");
        store.read(|data| {
            assert!(data.sessions.sessions[0].messages.is_empty());
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_send_while_replying_stays_out_of_the_transcript() {
        use crate::wait::WaitRequest;

        let (store, dir) = temp_store("grok-replying-queue");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        store.op_upsert_empty_session("mcp-8-3").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        assert!(!grok_send_waits_for_queue(&wait, "mcp-8-3"));
        wait.start_replying_from_user("mcp-8-3", "mcp-8-3");
        assert!(grok_send_waits_for_queue(&wait, "mcp-8-3"));
        let held = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            "mcp-8-3",
            "先排队".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(held, Value::Bool(false));
        store.read(|data| {
            assert!(
                data.sessions.sessions[0].messages.is_empty(),
                "回复中不能先写进聊天"
            );
        });
        assert!(wait.is_replying("mcp-8-3"));

        let grok_id = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.start_replying_from_user(grok_id, grok_id);
        let held_acp = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            grok_id,
            "也排队".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(held_acp, Value::Bool(false));

        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-queue".into(),
                session_id: "mcp-8-3".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: Some("grok".into()),
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
        );
        wait.start_replying_from_user("mcp-8-3", "mcp-8-3");
        assert!(
            !grok_send_waits_for_queue(&wait, "mcp-8-3"),
            "有等待时要投进等待，即使侧栏还标着回复中"
        );
        let delivered = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            "mcp-8-3",
            "这句进等待".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(delivered, Value::Bool(true));
        store.read(|data| {
            assert_eq!(data.sessions.sessions[0].messages.len(), 1);
            assert_eq!(data.sessions.sessions[0].messages[0].body, "这句进等待");
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_send_after_a_silent_clear_stays_out_of_the_transcript() {
        use crate::wait::Pulse;

        let (store, dir) = temp_store("grok-file-hold");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        store.op_upsert_empty_session("mcp-8-4").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        let now = crate::store::now_ms();
        assert!(wait.note_external_activity("mcp-8-4", now));
        assert!(wait.note_pulse("mcp-8-4", Pulse::Aborted, now));
        assert!(!wait.is_replying("mcp-8-4"));
        let held = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            "mcp-8-4",
            "还在这一轮".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(held, Value::Bool(false));
        store.read(|data| {
            assert!(
                data.sessions.sessions[0].messages.is_empty(),
                "文件还在写时不能先写进聊天"
            );
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_send_to_a_parked_wait_stays_out_of_the_transcript() {
        use crate::wait::WaitRequest;

        let (store, dir) = temp_store("grok-parked-queue");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        store.op_upsert_empty_session("mcp-8-5").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        wait.register_connection("c-park".into(), None, Some(7));
        wait.enqueue_in_workspace(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-park".into(),
                session_id: "mcp-8-5".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: Some("grok".into()),
                grok_session_id: None,
                tool_call_id: None,
            },
            Some("c-park".into()),
            None,
            None,
        );
        wait.park_client("c-park");
        assert!(wait.only_parked_waits("mcp-8-5"));
        let held = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            "mcp-8-5",
            "先别写进聊天".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(held, Value::Bool(false));
        store.read(|data| {
            assert!(
                data.sessions.sessions[0].messages.is_empty(),
                "挂起的等待收不到回复，不能先写进聊天"
            );
        });
        assert!(
            wait.only_parked_waits("mcp-8-5"),
            "没投递成功就不能把挂起的等待摘掉"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 等待已经挂上，之后文件还在动：侧栏仍是「等待回复」，这一句要投进当前等待。
    #[test]
    fn grok_send_while_files_move_after_the_wait_still_enters_that_wait() {
        use crate::wait::WaitRequest;

        let (store, dir) = temp_store("grok-wait-still-writing");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        store.op_upsert_empty_session("mcp-8-6").unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-live".into(),
                session_id: "mcp-8-6".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: Some("grok".into()),
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            None,
        );
        assert!(
            !grok_send_waits_for_queue(&wait, "mcp-8-6"),
            "等待挂上且没有新的文件活动时，发送仍投进等待"
        );
        wait.note_external_activity("mcp-8-6", crate::store::now_ms().saturating_add(5));
        assert!(
            !grok_send_waits_for_queue(&wait, "mcp-8-6"),
            "能投递的等待不能因为随后的文件活动改去排队"
        );
        let delivered = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            "mcp-8-6",
            "这句进当前等待".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(delivered, Value::Bool(true));
        store.read(|data| {
            assert_eq!(data.sessions.sessions[0].messages.len(), 1);
            assert_eq!(data.sessions.sessions[0].messages[0].body, "这句进当前等待");
        });
        assert!(
            wait.pending_request_ids("mcp-8-6").is_empty(),
            "投进当前等待后，这条等待应该摘掉"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// `session/prompt` 还堵在 wait_for_user_input 里：下一句要进这条等待，不能留在待发队列。
    #[test]
    fn grok_send_while_prompt_still_open_enters_the_open_wait() {
        use std::sync::mpsc;
        use std::time::Duration;

        use crate::wait::{BridgeReply, WaitRequest};

        struct ClearGenerating {
            session_id: &'static str,
        }
        impl Drop for ClearGenerating {
            fn drop(&mut self) {
                crate::platforms::grok::global().test_set_generating(self.session_id, false);
            }
        }

        let (store, dir) = temp_store("grok-prompt-open-wait");
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        let session_id = "mcp-8-7";
        let _clear = ClearGenerating { session_id };
        store.op_upsert_empty_session(session_id).unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        let (tx, rx) = mpsc::channel();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r-open-prompt".into(),
                session_id: session_id.into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: Some("grok".into()),
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            Some(tx),
        );
        let runtime = crate::platforms::grok::global();
        runtime.test_set_generating(session_id, true);
        let delivered = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            session_id,
            "这样设计是否合理".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(delivered, Value::Bool(true));
        match rx.recv_timeout(Duration::from_secs(1)).expect("resolve") {
            BridgeReply::Resolve {
                text,
                session_id: sid,
                ..
            } => {
                assert_eq!(text, "这样设计是否合理");
                assert_eq!(sid, session_id);
            }
            other => panic!("expected resolve, got {other:?}"),
        }
        store.read(|data| {
            assert_eq!(data.sessions.sessions[0].messages.len(), 1);
            assert_eq!(
                data.sessions.sessions[0].messages[0].body,
                "这样设计是否合理"
            );
        });
        assert!(
            wait.pending_request_ids(session_id).is_empty(),
            "投进当前等待后，这条等待应该摘掉"
        );
        assert!(
            runtime.is_generating(session_id),
            "投进等待不能清掉还在跑的 prompt"
        );
        // 投递会点亮 replying。先收掉，第二次才只靠 is_generating 入队。
        wait.end_replying(session_id);
        let held = resolve_or_resume_and_append(
            &store,
            &wait,
            &bridge,
            session_id,
            "没有等待就排队".into(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(held, Value::Bool(false));
        store.read(|data| {
            assert_eq!(
                data.sessions.sessions[0].messages.len(),
                1,
                "没有可投递的等待时，生成中的下一句不能写进聊天"
            );
        });
        let _ = fs::remove_dir_all(&dir);
    }

    /// Grok 等在工具上时，图要落成工作区文件，正文只带路径。
    /// image 块会被收成 base64 文本，模型认不出。
    #[test]
    fn grok_wait_reply_points_the_model_at_a_workspace_file() {
        use crate::wait::{BridgeReply, WaitRequest};
        use std::sync::mpsc;

        let (store, dir) = temp_store("grok-reply-images");
        store.op_upsert_empty_session("mcp-4-1").unwrap();
        store
            .op_restamp_workspace("mcp-4-1", &dir.to_string_lossy())
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), serde_json::json!("grok"));
            })
            .unwrap();
        let wait = WaitState::default();
        let (tx, rx) = mpsc::channel();
        wait.enqueue(
            WaitRequest {
                execution_report: None,
            decision: None,
                request_id: "r1".into(),
                session_id: "mcp-4-1".into(),
                composer_id: None,
                message: "ask".into(),
                prompt: "ask".into(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                deadline_ms: 0,
                progress_total_ms: 0,
                mcp_client: Some("grok".into()),
                grok_session_id: None,
                tool_call_id: None,
            },
            None,
            Some(tx),
        );
        let images = vec![json!({
            "name": "shot.png",
            "mimeType": "image/png",
            "data": "QUJD"
        })];
        assert_eq!(
            resolve_and_append(&store, &wait, "mcp-4-1", "看这张".into(), images).unwrap(),
            Value::Bool(true)
        );
        match rx.try_recv() {
            Ok(BridgeReply::Resolve { text, images, .. }) => {
                assert!(text.contains("看这张"), "{text}");
                assert!(text.contains("[Image #1:"), "{text}");
                assert!(images.is_empty(), "Grok 这条不再附带 image 块: {images:?}");
                let path = text
                    .lines()
                    .find_map(|line| {
                        line.trim()
                            .strip_prefix("[Image #1: ")
                            .and_then(|rest| rest.strip_suffix(']'))
                    })
                    .expect("path");
                assert_eq!(fs::read(path).unwrap(), b"ABC");
                let _ = fs::remove_file(path);
            }
            other => panic!("bridge 应收到 Resolve，实际 {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_value_from_frontend_deserializes_with_unknown_and_missing_keys() {
        // 模拟前端 update_settings 传来的对象：含未知键 + 缺失键
        let incoming = json!({
            "autoRenew": false,
            "fontSize": 15,
            "autoReplySessions": { "s1": { "enabled": true, "text": "ok", "maxCount": 2, "usedCount": 1 } },
            "globalPayload": { "enabled": true, "position": "prefix", "text": "t" },
            "someFutureKey": [1, 2, 3]
        });
        let s: Settings = serde_json::from_value(incoming).unwrap();
        assert!(!s.auto_renew);
        assert_eq!(s.font_size, 15.0);
        assert_eq!(s.max_messages, Settings::default().max_messages);
        let back = serde_json::to_value(&s).unwrap();
        assert_eq!(back["someFutureKey"], json!([1, 2, 3]));
        assert_eq!(back["globalPayload"]["position"], "prefix");
        assert_eq!(back["autoReplySessions"]["s1"]["usedCount"], 1);
    }
}
