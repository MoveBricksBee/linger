//! Linger workbench-hook transport (M-C step-1): the `/linger-bridge/*` HTTP + SSE
//! server the ALREADY-INSTALLED `cursor-patch.ps1` hook talks to on port 7801.
//!
//! Direction is opposite to the linger `/auto-chat/*` poll model: here Rust owns the
//! retry loop and PUSHES RPC commands to the hook over SSE; the hook is a thin executor
//! (`composer.create/submit/getStatus/stop/delete/probe/select`) that replies via
//! `POST /linger-bridge/command-result`.
//!
//! Endpoints (carved from cursor-patch.ps1 Build-IIFE):
//!   POST /linger-bridge/heartbeat        -> { pollMs }
//!   GET  /linger-bridge/events?clientId= -> SSE (hello / ping / command)
//!   POST /linger-bridge/command-result   -> { id, ok, result?, error? }
//!   POST /linger-bridge/composer/state   -> { ts, clientId, composers[] }
//!   POST /linger-bridge/conversation     -> { composerId, bubbles[], done }
//! All responses carry permissive CORS (webview fetches with mode:"cors").

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::state::{normalize_composer_mode, AutoChatState};
use crate::store::{gen_id, now_ms};

pub const DEFAULT_LINGER_BRIDGE_PORT: u16 = 7801;
const DEFAULT_POLL_MS: i64 = 2000;
const PING_INTERVAL: Duration = Duration::from_secs(15);
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// 目标 id 里窗口与项目之间的分隔：`<clientId>::<workspaceId>`。
///
/// Cursor Agents（glass）窗口一个窗口装 N 个项目。面板与手机端要按项目列目标，而 SSE 通道、
/// 心跳表都只认窗口——所以「项目」以这种复合 id 存在于所有选择器与任务里，只在 [`LingerBridge::send_command`]
/// 这一处拆开：窗口那半找通道，项目那半塞进 `composer.create` 的 `options.workspaceId`。
/// 经典窗口没有 `::`，`split_target` 原样返回，既有调用方一个字不用改。
pub const TARGET_SEP: &str = "::";

pub fn target_id(client_id: &str, workspace_id: &str) -> String {
    if workspace_id.is_empty() {
        client_id.to_string()
    } else {
        format!("{client_id}{TARGET_SEP}{workspace_id}")
    }
}

pub fn split_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once(TARGET_SEP) {
        Some((client, workspace)) if !workspace.is_empty() => (client, Some(workspace)),
        Some((client, _)) => (client, None),
        None => (target, None),
    }
}

/// 与前端 `lingerNormalizeGroupKey` 同一套：trim、`\`→`/`、去 `//?/` 前缀、去尾 `/`、小写。
/// Mac 上再折 `/private/tmp`、`/private/var` 并做 NFD。比较键不写回会话路径。
pub fn normalize_group_key(raw: &str) -> String {
    normalize_group_key_folded(raw, cfg!(target_os = "macos"))
}

pub fn normalize_group_key_folded(raw: &str, fold_mac: bool) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = replaced
        .strip_prefix("//?/")
        .unwrap_or(replaced.as_str())
        .trim_end_matches('/');
    let value = stripped.to_ascii_lowercase();
    if fold_mac {
        crate::host::mac_compare_key(&value)
    } else {
        value
    }
}

fn composer_live_from(inner: &Inner) -> Value {
    let now = now_ms();
    let mut map = serde_json::Map::new();
    for (client_id, meta) in &inner.clients {
        if !inner.sse.contains_key(client_id) {
            continue;
        }
        let Some(list) = meta
            .composer_state
            .get("composers")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for composer in list {
            let Some(id) = composer
                .get("composerId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let mut unified =
                normalize_composer_mode(composer.get("unifiedMode").and_then(Value::as_str));
            let generating = composer
                .get("generating")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut pending = composer
                .get("pendingDecision")
                .cloned()
                .filter(|value| !value.is_null());
            let mut decisions=composer.get("decisions").and_then(Value::as_array).cloned().unwrap_or_else(||pending.clone().into_iter().collect());
            let mut model_config = composer
                .get("modelConfig")
                .cloned()
                .or_else(|| composer.get("model_config").cloned())
                .and_then(normalize_live_model_config);
            if let Some(override_state) = inner.live_overrides.get(id) {
                if let Some(ignored) = override_state.ignored_bubble_id.as_deref() {
                    decisions.retain(|c|c["bubbleId"]!=ignored);
                    if pending
                        .as_ref()
                        .and_then(|value| value.get("bubbleId").and_then(Value::as_str))
                        == Some(ignored)
                    {
                        pending = None;
                    }
                }
                if now <= override_state.until_ms {
                    if let Some(mode) = override_state.unified_mode.as_deref() {
                        unified = mode.to_string();
                    }
                    if let Some(config) = override_state.model_config.clone() {
                        model_config = Some(config);
                    }
                }
            }
            pending=decisions.first().cloned();
            map.insert(
                id.to_string(),
                json!({
                    "unifiedMode": unified,
                    "generating": generating,
                    "pendingDecision": pending.unwrap_or(Value::Null),
                    "decisionCount":decisions.len(),"decisions":decisions,
                    "modelConfig": model_config.unwrap_or(Value::Null),
                }),
            );
        }
    }
    Value::Object(map)
}

/// 心跳里 glass 窗口报的一个项目（`cursor-patch.ps1` IIFE 的 `workspaces[]`：有 agent 的工作区 ∪ 侧栏手动添加的，
/// 去掉用户移掉的）。`repo_name` 是 Cursor 侧栏「Repositories」显示的那个 `owner/repo`，没有远端就空。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatWorkspace {
    pub id: String,
    pub name: String,
    pub path: String,
    pub repo_name: String,
    pub active: bool,
    pub materialized: bool,
    pub last_used_at: i64,
}

/// 解析心跳的 `workspaces[]`；没有这个键（经典窗口 / 老补丁）就是空表。`id` 空的条目丢弃。
pub fn heartbeat_workspaces(heartbeat: &Value) -> Vec<HeartbeatWorkspace> {
    heartbeat
        .get("workspaces")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|ws| {
                    let id = ws.get("id").and_then(Value::as_str)?.trim();
                    if id.is_empty() {
                        return None;
                    }
                    let text = |key: &str| {
                        ws.get(key)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string()
                    };
                    Some(HeartbeatWorkspace {
                        id: id.to_string(),
                        name: text("name"),
                        path: text("path"),
                        repo_name: text("repoName"),
                        active: ws.get("active").and_then(Value::as_bool).unwrap_or(false),
                        materialized: ws
                            .get("materialized")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        last_used_at: ws
                            .get("lastUsedAt")
                            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                            .unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

static SSE_GEN: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct ClientMeta {
    heartbeat: Value,
    composer_state: Value,
    last_seen_ms: i64,
}

#[derive(Debug, Clone, Default)]
struct LiveOverride {
    unified_mode: Option<String>,
    model_config: Option<Value>,
    until_ms: i64,
    ignored_bubble_id: Option<String>,
}

fn normalize_live_model_config(raw: Value) -> Option<Value> {
    if raw.is_null() {
        return None;
    }
    let name = raw
        .get("modelName")
        .or_else(|| raw.get("model_name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| {
            raw.get("selectedModels")
                .or_else(|| raw.get("selected_models"))
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("modelId").or_else(|| row.get("model_id")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })?;
    let max_mode = raw
        .get("maxMode")
        .or_else(|| raw.get("max_mode"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let params = raw
        .get("params")
        .or_else(|| raw.get("modelParams"))
        .or_else(|| {
            raw.get("selectedModels")
                .or_else(|| raw.get("selected_models"))
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("parameters"))
        })
        .and_then(Value::as_array)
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
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(json!({
        "modelName": name,
        "maxMode": max_mode,
        "params": params,
    }))
}

#[derive(Default)]
struct Inner {
    server_port: Option<u16>,
    poll_ms: i64,
    /// clientId -> (generation, SSE frame sender)
    sse: HashMap<String, (u64, mpsc::Sender<String>)>,
    /// clientId -> heartbeat/state metadata (independent of SSE lifecycle)
    clients: HashMap<String, ClientMeta>,
    /// command id -> result waiter
    pending: HashMap<String, mpsc::Sender<Value>>,
    live_overrides: HashMap<String, LiveOverride>,
}

const MODE_GRACE_MS: i64 = 2500;

#[derive(Clone)]
pub struct LingerBridge {
    inner: Arc<Mutex<Inner>>,
}

impl Default for LingerBridge {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                poll_ms: DEFAULT_POLL_MS,
                ..Default::default()
            })),
        }
    }
}

impl LingerBridge {
    pub fn set_server_port(&self, port: u16) {
        self.inner.lock().unwrap().server_port = Some(port);
    }

    pub fn heartbeat(&self, payload: &Value) -> Value {
        let client_id = payload
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut inner = self.inner.lock().unwrap();
        if !client_id.is_empty() {
            let entry = inner
                .clients
                .entry(client_id)
                .or_insert_with(|| ClientMeta {
                    heartbeat: Value::Null,
                    composer_state: json!({ "composers": [] }),
                    last_seen_ms: now_ms(),
                });
            entry.heartbeat = payload.clone();
            entry.last_seen_ms = now_ms();
        }
        json!({ "pollMs": inner.poll_ms })
    }

    pub fn set_composer_state(&self, payload: &Value) {
        let reported = payload
            .get("clientId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let mut inner = self.inner.lock().unwrap();
        // 已装补丁的 tick 历史上只报 `{ ts, composers }`，没有 clientId。
        // 恰好一个窗口连着 SSE 时记到那扇窗；多窗口对不上就丢掉，避免张冠李戴。
        let client_id = if reported.is_empty() {
            let mut ids = inner.sse.keys();
            match (ids.next(), ids.next()) {
                (Some(id), None) => id.clone(),
                _ => return,
            }
        } else {
            reported
        };
        let entry = inner
            .clients
            .entry(client_id)
            .or_insert_with(|| ClientMeta {
                heartbeat: Value::Null,
                composer_state: json!({ "composers": [] }),
                last_seen_ms: now_ms(),
            });
        entry.composer_state = payload.clone();
        entry.last_seen_ms = now_ms();
    }

    /// Register a fresh SSE channel for `client_id`; returns the receiver the
    /// connection thread drains. Any previous channel for the id is superseded.
    pub(crate) fn register_sse(&self, client_id: &str) -> (u64, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel::<String>();
        let generation = SSE_GEN.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap();
        inner.sse.insert(client_id.to_string(), (generation, tx));
        (generation, rx)
    }

    /// 摘掉这一代 SSE 通道。返回 false 表示它早被新一代连接顶掉了——
    /// 那种情况下窗口仍然在线，调用方不能顺手把它标成掉线。
    fn unregister_sse(&self, client_id: &str, generation: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        match inner.sse.get(client_id) {
            Some((gen, _)) if *gen == generation => {
                inner.sse.remove(client_id);
                true
            }
            _ => false,
        }
    }

    pub fn resolve_result(&self, payload: &Value) {
        let id = payload.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() {
            return;
        }
        let waiter = {
            let mut inner = self.inner.lock().unwrap();
            inner.pending.remove(id)
        };
        if let Some(tx) = waiter {
            let _ = tx.send(payload.clone());
        }
    }

    /// Push an RPC command frame to the hook and block until the matching
    /// `command-result` arrives (or timeout / client offline).
    ///
    /// `client_id` 可以是 `<clientId>::<workspaceId>` 的项目目标（见 [`TARGET_SEP`]）：通道按窗口那半找，
    /// 项目那半只对 `composer.create` 有意义——写进 `payload.options.workspaceId`，hook 在 glass 窗口里
    /// 据此把对话建到那个项目。其它命令（stop / submit / getStatus…）本来就按 composerId 定位，不需要它。
    pub fn send_command(
        &self,
        client_id: &str,
        cmd: &str,
        payload: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let target = client_id;
        let (client_id, workspace_id) = split_target(target);
        let payload = match workspace_id {
            Some(workspace_id) if cmd == "composer.create" => {
                let mut payload = if payload.is_object() {
                    payload
                } else {
                    json!({})
                };
                let options = payload
                    .as_object_mut()
                    .expect("payload is an object")
                    .entry("options")
                    .or_insert_with(|| json!({}));
                if !options.is_object() {
                    *options = json!({});
                }
                options["workspaceId"] = Value::String(workspace_id.to_string());
                payload
            }
            _ => payload,
        };
        let id = gen_id("cmd");
        let (rtx, rrx) = mpsc::channel::<Value>();
        let frame_json = json!({ "id": id, "cmd": cmd, "payload": payload });
        let frame = format!("event: command\ndata: {}\n\n", frame_json);

        {
            let mut inner = self.inner.lock().unwrap();
            let Some((_, sender)) = inner.sse.get(client_id) else {
                return Err(format!("client not connected via SSE: {target}"));
            };
            if sender.send(frame).is_err() {
                inner.sse.remove(client_id);
                return Err(format!("client SSE channel closed: {target}"));
            }
            inner.pending.insert(id.clone(), rtx);
        }

        let result = rrx.recv_timeout(timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT));
        self.inner.lock().unwrap().pending.remove(&id);
        match result {
            Ok(value) => {
                if value.get("ok").and_then(Value::as_bool) == Some(false) {
                    Err(value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("command failed")
                        .to_string())
                } else {
                    Ok(value.get("result").cloned().unwrap_or(Value::Null))
                }
            }
            Err(_) => Err(format!("command timeout: {cmd} on {target}")),
        }
    }

    pub fn composer_live(&self) -> Value {
        let snapshot = {
            let inner = self.inner.lock().unwrap();
            composer_live_from(&inner)
        };
        crate::platforms::decisions::merge_live(snapshot)
    }

    pub fn note_set_mode(&self, composer_id: &str, mode: &str) {
        let now = now_ms();
        let mut inner = self.inner.lock().unwrap();
        let entry = inner
            .live_overrides
            .entry(composer_id.to_string())
            .or_default();
        entry.unified_mode = Some(mode.to_string());
        entry.until_ms = now.saturating_add(MODE_GRACE_MS);
    }

    pub fn note_set_model(&self, composer_id: &str, model_config: Value) {
        let Some(config) = normalize_live_model_config(model_config) else {
            return;
        };
        let now = now_ms();
        let mut inner = self.inner.lock().unwrap();
        let entry = inner
            .live_overrides
            .entry(composer_id.to_string())
            .or_default();
        entry.model_config = Some(config);
        entry.until_ms = now.saturating_add(MODE_GRACE_MS);
    }

    pub fn note_resolved(&self, composer_id: &str, bubble_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let entry = inner
            .live_overrides
            .entry(composer_id.to_string())
            .or_default();
        entry.ignored_bubble_id = Some(bubble_id.to_string());
    }

    pub fn connected_clients(&self) -> Vec<String> {
        self.inner.lock().unwrap().sse.keys().cloned().collect()
    }

    /// 恰好一个窗口连着 SSE 时返回它。对话表对不上又不能逐窗口乱试时，停会话走这里。
    pub fn sole_connected_client(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        let mut ids = inner.sse.keys();
        match (ids.next(), ids.next()) {
            (Some(id), None) => Some(id.clone()),
            _ => None,
        }
    }

    /// 这个窗口最近一次心跳报的工作区文件夹：经典窗口的 `workspacePaths`（`WORKSPACE_FOLDER_PATHS`
    /// 原文，多根工作区有多条），再并上 glass 窗口 `workspaces[]` 里各项目的 `path`——Cursor 3 的
    /// Agents 窗口不绑定任何文件夹，`workspacePaths` 恒空，项目全在后者里；不并的话对话流预建的
    /// 门禁在 glass 下永远过不去（2026-09-08 真机：新会话只能等到 agent 第一条等待才出现）。
    /// 去重、保序。不要求 SSE 在线：对话流帧本身就是这个窗口刚刚发来的。
    pub fn workspace_paths_of(&self, client_id: &str) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let Some(heartbeat) = inner.clients.get(client_id).map(|meta| &meta.heartbeat) else {
            return Vec::new();
        };
        let mut out: Vec<String> = heartbeat
            .get("workspacePaths")
            .and_then(Value::as_array)
            .map(|paths| {
                paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        for workspace in heartbeat_workspaces(heartbeat) {
            if !workspace.path.is_empty() && !out.contains(&workspace.path) {
                out.push(workspace.path);
            }
        }
        out
    }

    /// composer 表里 `name` 与 `name` 逐字相同、且 id 是 UUID 的对话：恰好一条才返回。
    ///
    /// 给重启后临时号回贴用。同一 id 出现在两个窗口算一条；两条不同 id 同名就不猜。
    pub fn unique_composer_id_with_name(&self, name: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let inner = self.inner.lock().unwrap();
        let mut found: Option<String> = None;
        for meta in inner.clients.values() {
            let Some(list) = meta
                .composer_state
                .get("composers")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for composer in list {
                let Some(id) = composer
                    .get("composerId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
                else {
                    continue;
                };
                let reported = composer
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if reported != name {
                    continue;
                }
                match &found {
                    None => found = Some(id.to_string()),
                    Some(seen) if seen == id => {}
                    Some(_) => return None,
                }
            }
        }
        found
    }

    /// 哪个窗口正承载这个对话：按各窗口最近一次上报的 composer 表反查
    /// （`POST /linger-bridge/composer/state`，每拍最多 50 条），只认还连着 SSE 的窗口——
    /// 命令要经 SSE 送过去，掉线的窗口查到也没用。
    pub fn client_for_composer(&self, composer_id: &str) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner
            .clients
            .iter()
            .filter(|(id, _)| inner.sse.contains_key(*id))
            .find(|(_, meta)| {
                meta.composer_state
                    .get("composers")
                    .and_then(Value::as_array)
                    .is_some_and(|list| {
                        list.iter().any(|c| {
                            c.get("composerId").and_then(Value::as_str) == Some(composer_id)
                        })
                    })
            })
            .map(|(id, _)| id.clone())
    }

    /// 该窗口最近动过的对话：心跳 composer 表里 `lastUpdatedAt` 最大的那条。
    /// 手机「新建会话」用它的模型配置当默认值（「上一个会话的设置」）。
    pub fn latest_composer_of(&self, client_id: &str) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        let meta = inner.clients.get(client_id)?;
        meta.composer_state
            .get("composers")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(|c| {
                let id = c.get("composerId").and_then(Value::as_str)?;
                // 补丁给的是毫秒时间戳；JS 侧偶有浮点，别让 as_i64 把它整成 0。
                let updated = c
                    .get("lastUpdatedAt")
                    .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                    .unwrap_or(0);
                (!id.is_empty()).then(|| (updated, id.to_string()))
            })
            .max_by_key(|(updated, _)| *updated)
            .map(|(_, id)| id)
    }

    /// 在线目标的概要（手机端「新建会话」选目标用）。只列连着 SSE 的窗口，理由同上。
    ///
    /// 经典窗口一条：clientId + 心跳里的标题 / 工作区 / 焦点。glass（Cursor Agents）窗口报了 `workspaces[]`
    /// 就**展开成每项目一条**：`clientId` 是 `<窗口>::<项目>` 的目标 id，`title` 是项目名、`workspacePaths`
    /// 是项目路径、`focused` 只落在「窗口有焦点且是当前项目」那一条——手机端按这几个字段起名、配色、默认选中，
    /// 不必知道 glass 是什么。窗口本身不单列：它没有工作区，选了也不知道会开到哪个项目里。
    pub fn client_summaries(&self) -> Vec<Value> {
        let inner = self.inner.lock().unwrap();
        let mut out: Vec<Value> = Vec::new();
        for (id, meta) in inner
            .clients
            .iter()
            .filter(|(id, _)| inner.sse.contains_key(*id))
        {
            let hb = &meta.heartbeat;
            let title = hb.get("title").and_then(Value::as_str).unwrap_or("");
            let focused = hb.get("focused").and_then(Value::as_bool).unwrap_or(false);
            let composer_count = hb.get("composerCount").and_then(Value::as_u64).unwrap_or(0);
            let workspaces = heartbeat_workspaces(hb);
            if workspaces.is_empty() {
                let paths = hb
                    .get("workspacePaths")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let first = paths.get(0).and_then(Value::as_str).unwrap_or("");
                out.push(json!({
                    "clientId": id,
                    "windowClientId": id,
                    "workspaceId": Value::Null,
                    "title": title,
                    "windowTitle": title,
                    "repoName": "",
                    "workspacePaths": paths,
                    "lingerManaged": linger_managed_of(first),
                    "focused": focused,
                    "active": focused,
                    "materialized": true,
                    "lastUsedAt": 0,
                    "composerCount": composer_count,
                    "lastSeenMs": meta.last_seen_ms,
                }));
                continue;
            }
            for ws in workspaces {
                let paths: Vec<&str> = if ws.path.is_empty() {
                    vec![]
                } else {
                    vec![ws.path.as_str()]
                };
                out.push(json!({
                    "clientId": target_id(id, &ws.id),
                    "windowClientId": id,
                    "workspaceId": ws.id,
                    "title": if ws.name.is_empty() { title } else { ws.name.as_str() },
                    "windowTitle": title,
                    "repoName": ws.repo_name,
                    "workspacePaths": paths,
                    "lingerManaged": linger_managed_of(&ws.path),
                    "focused": focused && ws.active,
                    "active": ws.active,
                    "materialized": ws.materialized,
                    "lastUsedAt": ws.last_used_at,
                    "composerCount": composer_count,
                    "lastSeenMs": meta.last_seen_ms,
                }));
            }
        }
        out.sort_by(|a, b| {
            let flag = |v: &Value, key: &str| v[key].as_bool().unwrap_or(false);
            flag(b, "focused")
                .cmp(&flag(a, "focused"))
                .then_with(|| flag(b, "active").cmp(&flag(a, "active")))
                .then_with(|| b["lastUsedAt"].as_i64().cmp(&a["lastUsedAt"].as_i64()))
                .then_with(|| b["lastSeenMs"].as_i64().cmp(&a["lastSeenMs"].as_i64()))
        });
        out
    }

    /// 侧栏组头「+」：按组路径从在线 summaries 里挑目标。多条时沿 summaries 已有排序取第一条。
    /// 对不上或没在线窗口 → `None`，不换到别的项目。
    pub fn resolve_client_for_workspace(&self, workspace: &str) -> Option<String> {
        self.resolve_client_for_workspace_prefer(workspace, None)
    }

    /// 手机空草稿可以点名窗口。只在该窗口的首个工作区仍是这个项目时采用，否则退回在线顺序的第一条。
    pub fn resolve_client_for_workspace_prefer(
        &self,
        workspace: &str,
        preferred: Option<&str>,
    ) -> Option<String> {
        let want = normalize_group_key(workspace);
        if want.is_empty() {
            return None;
        }
        let summaries = self.client_summaries();
        let client_on_workspace = |summary: &Value| -> Option<String> {
            let path = summary
                .get("workspacePaths")
                .and_then(|paths| paths.get(0))
                .and_then(Value::as_str)
                .unwrap_or("");
            if normalize_group_key(path) != want {
                return None;
            }
            summary
                .get("clientId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        };
        if let Some(preferred) = preferred.map(str::trim).filter(|id| !id.is_empty()) {
            if let Some(id) = summaries.iter().find_map(|summary| {
                let id = client_on_workspace(summary)?;
                (id == preferred).then_some(id)
            }) {
                return Some(id);
            }
        }
        summaries.into_iter().find_map(|summary| client_on_workspace(&summary))
    }

    #[allow(dead_code)]
    pub fn debug_snapshot(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let clients: Vec<Value> = inner
            .clients
            .iter()
            .map(|(id, meta)| {
                json!({
                    "clientId": id,
                    "lastSeenMs": meta.last_seen_ms,
                    "sseConnected": inner.sse.contains_key(id),
                    "heartbeat": meta.heartbeat,
                })
            })
            .collect();
        json!({
            "serverPort": inner.server_port,
            "pollMs": inner.poll_ms,
            "clients": clients,
            "pendingCommands": inner.pending.len(),
        })
    }
}

// ---------------------------------------------------------------------------
// HTTP + SSE server
// ---------------------------------------------------------------------------

pub struct LingerBridgeServer {
    pub port: u16,
}

/// `state` 不是可有可无的旁路：hook 的心跳与 SSE 就是**面板窗口列表唯一的来源**，
/// 这里不把它交给 `AutoChatState`，「选择需发送的目标窗口」就永远是空的。
pub fn start(
    bridge: LingerBridge,
    state: AutoChatState,
    app: AppHandle,
    port: u16,
) -> Result<LingerBridgeServer, String> {
    start_with(bridge, state, Some(app), port)
}

pub fn start_with(
    bridge: LingerBridge,
    state: AutoChatState,
    app: Option<AppHandle>,
    port: u16,
) -> Result<LingerBridgeServer, String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("bind linger-bridge listener on {port}: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("read linger-bridge addr: {e}"))?
        .port();
    bridge.set_server_port(bound);

    thread::Builder::new()
        .name("linger-bridge-http-accept".into())
        .spawn(move || accept_loop(listener, bridge, state, app))
        .map_err(|e| format!("spawn linger-bridge accept thread: {e}"))?;

    Ok(LingerBridgeServer { port: bound })
}

fn accept_loop(
    listener: TcpListener,
    bridge: LingerBridge,
    state: AutoChatState,
    app: Option<AppHandle>,
) {
    eprintln!(
        "[linger-bridge] http listening {}",
        listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "127.0.0.1:<unknown>".into())
    );
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let bridge = bridge.clone();
                let state = state.clone();
                let app = app.clone();
                let _ = thread::Builder::new()
                    .name("linger-bridge-http-client".into())
                    .spawn(move || {
                        if let Err(e) = handle_client(stream, &bridge, &state, app.as_ref()) {
                            eprintln!("[linger-bridge] client error: {e}");
                        }
                    });
            }
            Err(e) => eprintln!("[linger-bridge] accept failed: {e}"),
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    body: String,
}

fn handle_client(
    mut stream: TcpStream,
    bridge: &LingerBridge,
    state: &AutoChatState,
    app: Option<&AppHandle>,
) -> Result<(), String> {
    let request = read_request(&mut stream)?;

    if request.method == "OPTIONS" {
        return write_preflight(&mut stream);
    }

    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/linger-bridge/events") => {
            let client_id = query_param(&request.query, "clientId").unwrap_or_default();
            handle_sse(stream, bridge, state, &client_id)
        }
        ("POST", "/linger-bridge/heartbeat") => {
            let body = parse_body(&request.body);
            let reply = bridge.heartbeat(&body);
            // 面板的「选择需发送的目标窗口」读的是 AutoChatState 的注册表
            // （`auto_chat_get_progress` 与每一帧 `auto-chat:progress` 都取自它），
            // 而真正上报的只有这条心跳。不镜像过去，面板就永远停在「等待 Cursor 窗口上报」。
            // glass 窗口会展开成「窗口本体（带 workspaceCount，面板据此隐藏）+ 每项目一条」。
            let mut clients = heartbeat_client_payloads(&body);
            // HTTP 档位不由窗口上报——它是 Cursor 的用户级设置，hook 够不着
            // configurationService。心跳只是借这一拍去刷（`cursor_net` 自带缓存）。
            // 只盖到窗口本体那一条：项目条目不是窗口，档位对它们没有意义。
            if let (Some(mode), Some(window)) =
                (crate::cursor_net::cached_mode(), clients.first_mut())
            {
                window["networkType"] = Value::String(mode.network_type);
            }
            for client in &clients {
                state.register_client(client);
            }
            // 打开新项目时补写 linger.mdc。已装跳过；写失败不影响心跳 200。
            crate::commands::ensure_rules_for_open_workspaces(heartbeat_open_workspace_paths(
                &body,
            ));
            write_json(&mut stream, 200, &reply)
        }
        ("POST", "/linger-bridge/command-result") => {
            bridge.resolve_result(&parse_body(&request.body));
            write_json(&mut stream, 200, &json!({ "ok": true }))
        }
        ("POST", "/linger-bridge/composer/state") => {
            let body = parse_body(&request.body);
            let before = bridge.composer_live();
            bridge.set_composer_state(&body);
            if let Some(app) = app {
                crate::bridge::seed_sessions_from_composer_state(app, bridge, &body);
            }
            emit(app, "linger:composer-state", &body);
            if before != bridge.composer_live() {
                crate::bridge::request_state_push();
            }
            write_json(&mut stream, 200, &json!({ "ok": true }))
        }
        ("POST", "/linger-bridge/conversation") => {
            let body = parse_body(&request.body);
            // 先看这帧要不要把一条 Linger 还不认识的对话预建出来，再照旧转发给前端。
            // 测试环境没有 app（也就没有 Store / WaitState），整段跳过。
            if let (Some(app), Some(composer_id)) = (app, conversation_scaffold_composer_id(&body))
            {
                crate::autochat::session_stop::suppress_background_resume_if_needed(
                    app,
                    bridge,
                    &composer_id,
                );
            }
            if let (Some(app), Some(candidate)) = (app, conversation_seed_candidate(&body)) {
                crate::bridge::seed_session_from_stream(app, bridge, &candidate);
            }
            if let Some(app) = app {
                if let Some(mirror) =
                    app.try_state::<std::sync::Arc<crate::mirror::MirrorRuntime>>()
                {
                    mirror.ingest_stream(&body);
                }
            }
            emit(app, "linger:conversation", &body);
            write_json(&mut stream, 200, &json!({ "ok": true }))
        }
        _ => write_json(
            &mut stream,
            404,
            &json!({ "ok": false, "error": "not_found" }),
        ),
    }
}

/// 一帧对话流里「值得为它预建会话」的那部分：对话 id、来自哪个窗口、用户这一轮敲的话。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SeedCandidate {
    pub composer_id: String,
    pub client_id: String,
    pub text: String,
    pub created_ms: Option<i64>,
    pub images: Vec<Value>,
}

/// Cursor 气泡模型里 `type = 1` 是用户气泡（`mirror::model` 已实证）；hook 透传时可能是
/// 数字也可能是字串，两种都认。
fn is_user_bubble(bubble: &Value) -> bool {
    match bubble.get("type") {
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => s.trim() == "1",
        _ => false,
    }
}

/// 从 `/linger-bridge/conversation` 的一帧里挑出预建候选。
///
/// - `done:true` 是热窗收尾帧、`bubbles` 空是无内容帧、`composerId` 不是 UUID 形状的
///   不是真对话——都不算；
/// - 只看**最后一条**用户气泡：热窗首帧是整条对话的全量 dump，历史上每一句用户提问都在
///   里面，「正在进行的这一轮」是最后那条；
/// - 最后那条若是后台任务播报那种 `<timestamp>`/`<system_notification>` 全是脚手架的
///   伪用户气泡（`mirror::model::user_text` 剥空），这一轮就不是人发起的，不预建——
///   **不**回退到更早的真人提问，那是别的一轮的话。
pub(crate) fn conversation_seed_candidate(frame: &Value) -> Option<SeedCandidate> {
    if frame.get("done").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let composer_id = frame.get("composerId").and_then(Value::as_str)?.trim();
    if !crate::cursor_identity::looks_like_composer_id(composer_id) {
        return None;
    }
    let bubbles = frame.get("bubbles").and_then(Value::as_array)?;
    let last_user = bubbles.iter().rev().find(|bubble| is_user_bubble(bubble))?;
    let text = last_user
        .get("text")
        .and_then(Value::as_str)
        .and_then(crate::mirror::model::user_text)
        .filter(|text| !text.trim().is_empty())?;
    let images = crate::wait::load_images_from_refs(&crate::mirror::model::user_images(last_user));
    Some(SeedCandidate {
        composer_id: composer_id.to_string(),
        client_id: frame
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        text,
        created_ms: last_user
            .get("createdAt")
            .and_then(Value::as_str)
            .and_then(crate::mirror::model::iso_utc_to_ms),
        images,
    })
}

/// 最后一条用户气泡是 Cursor 后台收尾脚手架时，返回该对话 id。
///
/// 预建走 [`conversation_seed_candidate`]，脚手架会被 `user_text` 剥空，进不了那边。
/// 抑制后台续跑必须另开入口。
pub(crate) fn conversation_scaffold_composer_id(frame: &Value) -> Option<String> {
    if frame.get("done").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let composer_id = frame.get("composerId").and_then(Value::as_str)?.trim();
    if !crate::cursor_identity::looks_like_composer_id(composer_id) {
        return None;
    }
    let bubbles = frame.get("bubbles").and_then(Value::as_array)?;
    let last_user = bubbles.iter().rev().find(|bubble| is_user_bubble(bubble))?;
    let text = last_user.get("text").and_then(Value::as_str)?;
    crate::mirror::model::is_cursor_task_scaffold(text).then(|| composer_id.to_string())
}

fn handle_sse(
    mut stream: TcpStream,
    bridge: &LingerBridge,
    state: &AutoChatState,
    client_id: &str,
) -> Result<(), String> {
    let headers = "HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
Access-Control-Allow-Origin: *\r\n\
Access-Control-Allow-Headers: *\r\n\r\n";
    stream
        .write_all(headers.as_bytes())
        .map_err(|e| format!("sse headers: {e}"))?;
    stream
        .write_all(b"event: hello\ndata: {}\n\n")
        .map_err(|e| format!("sse hello: {e}"))?;
    stream.flush().ok();

    let (generation, rx) = bridge.register_sse(client_id);
    state.set_client_sse(client_id, true);
    eprintln!("[linger-bridge] sse connected client={client_id} gen={generation}");

    loop {
        match rx.recv_timeout(PING_INTERVAL) {
            Ok(frame) => {
                if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if stream.write_all(b"event: ping\ndata: {}\n\n").is_err()
                    || stream.flush().is_err()
                {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if bridge.unregister_sse(client_id, generation) {
        state.set_client_sse(client_id, false);
    }
    eprintln!("[linger-bridge] sse disconnected client={client_id} gen={generation}");
    Ok(())
}

/// 心跳 → 面板认识的窗口条目。
///
/// 面板算工作区名的办法是**把 `location` 当 URL 解析、取 `folder=` / `workspace=` 查询参数**
/// （linger 的 hook 直接塞 `window.location.href`）。linger 的 hook 报的是
/// `workspacePaths` 数组（来自 `WORKSPACE_FOLDER_PATHS`），字段对不上，
/// 所以这里按 `file:///` URI 把它拼回一条 `location`——否则每个窗口都显示「未识别工作区」，
/// 一排按钮长得一模一样，等于选不了。
///
/// 没有工作区（空窗口）时退回 hook 上报的 `url`，窗口本身照样要能被选中。
///
/// 返回的第一条永远是窗口本体。glass（Cursor Agents）窗口的心跳带 `workspaces[]` 时，窗口本体那条
/// 多带 `workspaceCount: n`（面板据此**不列它**——它没有工作区，选了也不知道会开到哪个项目里），
/// 后面跟着每项目一条：`clientId` 是 `<窗口>::<项目>` 的目标 id、`location` 用项目路径拼，
/// 面板于是把每个项目当成一个可选的「窗口」，一个字前端都不用改；派发时 `send_command` 再把它拆回去。
pub fn heartbeat_client_payloads(payload: &Value) -> Vec<Value> {
    let client_id = payload
        .get("clientId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let title = payload.get("title").and_then(Value::as_str).unwrap_or("");
    let focused = payload
        .get("focused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let workspace_paths: Vec<String> = payload
        .get("workspacePaths")
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let location = if workspace_paths.is_empty() {
        payload
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        folder_location(&workspace_paths)
    };
    let workspaces = heartbeat_workspaces(payload);

    let mut out = vec![json!({
        "clientId": client_id,
        "title": title,
        "location": location,
        "workspacePaths": workspace_paths,
        "focused": focused,
        "workspaceCount": workspaces.len(),
    })];
    for ws in workspaces {
        let paths: Vec<String> = if ws.path.is_empty() {
            vec![]
        } else {
            vec![ws.path.clone()]
        };
        out.push(json!({
            "clientId": target_id(client_id, &ws.id),
            "title": if ws.name.is_empty() { title } else { ws.name.as_str() },
            "location": if paths.is_empty() { String::new() } else { folder_location(&paths) },
            "workspacePaths": paths,
            "focused": focused && ws.active,
            "workspaceCount": 0,
        }));
    }
    out
}

/// 这一拍心跳里出现的工作区根：经典 `workspacePaths` 与 glass 展开后的项目 `path`。
pub(crate) fn heartbeat_open_workspace_paths(payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for client in heartbeat_client_payloads(payload) {
        let Some(paths) = client.get("workspacePaths").and_then(Value::as_array) else {
            continue;
        };
        for path in paths.iter().filter_map(Value::as_str) {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                continue;
            }
            if out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                continue;
            }
            out.push(trimmed.to_string());
        }
    }
    out
}

fn linger_managed_of(path: &str) -> bool {
    !path.is_empty() && crate::commands::rule_is_installed(path)
}

fn folder_location(workspace_paths: &[String]) -> String {
    let query: Vec<String> = workspace_paths
        .iter()
        .map(|path| format!("folder={}", encode_component(&file_uri(path))))
        .collect();
    format!("linger://window?{}", query.join("&"))
}

/// `C:\proj` -> `file:///C:/proj`。面板解 `location` 时正好有一支专门认 `file:///`
/// 并把它还原成本地路径，走这个形状比塞裸路径稳。
fn file_uri(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

/// `encodeURIComponent` 的等价保留集。
fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn emit(app: Option<&AppHandle>, event: &str, payload: &Value) {
    if let Some(app) = app {
        let _ = app.emit(event, payload.clone());
    }
}

fn read_request(stream: &mut TcpStream) -> Result<Request, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            return Err("connection closed before headers".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 1_048_576 {
            return Err("headers too large".into());
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_target = parts.next().unwrap_or("/");
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_target.to_string(), String::new()),
    };

    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }

    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("read body: {e}"))?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
    }
    let take = content_length.min(body_bytes.len());
    let body = String::from_utf8_lossy(&body_bytes[..take]).to_string();

    Ok(Request {
        method,
        path,
        query,
        body,
    })
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> Result<(), String> {
    let text = serde_json::to_string(body).map_err(|e| format!("serialize: {e}"))?;
    let response = format!(
        "HTTP/1.1 {status} OK\r\n\
Content-Type: application/json\r\n\
Access-Control-Allow-Origin: *\r\n\
Access-Control-Allow-Headers: *\r\n\
Content-Length: {}\r\n\
Connection: close\r\n\r\n{}",
        text.len(),
        text
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))
}

fn write_preflight(stream: &mut TcpStream) -> Result<(), String> {
    let response = "HTTP/1.1 204 No Content\r\n\
Access-Control-Allow-Origin: *\r\n\
Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
Access-Control-Allow-Headers: *\r\n\
Content-Length: 0\r\n\
Connection: close\r\n\r\n";
    stream
        .write_all(response.as_bytes())
        .map_err(|e| format!("write preflight: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))
}

fn parse_body(body: &str) -> Value {
    if body.trim().is_empty() {
        return Value::Null;
    }
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push(hi << 4 | lo);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    fn post(port: u16, path: &str, body: Value) -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let body_text = body.to_string();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_text.len(),
            body_text
        );
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((n, v)) = line.split_once(':') {
                if n.trim().eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut buf = vec![0u8; content_length];
        reader.read_exact(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    /// Fake hook: open SSE, read frames; on a `command` event, POST command-result.
    fn spawn_fake_hook(port: u16, client_id: &str) -> thread::JoinHandle<()> {
        let client_id = client_id.to_string();
        thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let req = format!(
                "GET /linger-bridge/events?clientId={client_id} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).unwrap();
            stream.flush().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            // skip response headers
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
            }

            let mut current_event = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                let line = line.trim_end();
                if let Some(ev) = line.strip_prefix("event: ") {
                    current_event = ev.to_string();
                } else if let Some(data) = line.strip_prefix("data: ") {
                    if current_event == "command" {
                        let frame: Value = serde_json::from_str(data).unwrap();
                        let id = frame["id"].as_str().unwrap().to_string();
                        let cmd = frame["cmd"].as_str().unwrap().to_string();
                        // reply with an echo result over a fresh POST connection
                        post(
                            port,
                            "/linger-bridge/command-result",
                            json!({
                                "id": id,
                                "ok": true,
                                "result": { "echo": cmd, "composerId": "cmp-fake" }
                            }),
                        );
                        return; // one command is enough for the test
                    }
                }
            }
        })
    }

    #[test]
    fn heartbeat_returns_poll_ms_and_tracks_client() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        let res = post(
            server.port,
            "/linger-bridge/heartbeat",
            json!({ "clientId": "c1", "composerCount": 0 }),
        );
        assert_eq!(res["pollMs"], DEFAULT_POLL_MS);
        assert_eq!(bridge.debug_snapshot()["clients"][0]["clientId"], "c1");
    }

    #[test]
    fn send_command_roundtrips_through_sse_to_result() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        let hook = spawn_fake_hook(server.port, "c1");

        // wait until the SSE client registers
        for _ in 0..100 {
            if bridge.connected_clients().contains(&"c1".to_string()) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(bridge.connected_clients().contains(&"c1".to_string()));

        let result = bridge
            .send_command(
                "c1",
                "composer.getStatus",
                json!({ "composerId": "cmp-fake" }),
                Some(Duration::from_secs(3)),
            )
            .unwrap();
        assert_eq!(result["echo"], "composer.getStatus");
        assert_eq!(result["composerId"], "cmp-fake");
        hook.join().unwrap();
    }

    #[test]
    fn send_command_to_missing_client_errors_fast() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        let _ = server;
        let err = bridge
            .send_command(
                "ghost",
                "composer.stop",
                json!({}),
                Some(Duration::from_millis(200)),
            )
            .unwrap_err();
        assert!(err.contains("not connected"), "got: {err}");
    }

    /// 一条真实的 hook 心跳打进来，窗口就得出现在面板的列表里。
    ///
    /// 这两半以前是断的：心跳只进 `LingerBridge`，而面板读的是
    /// `AutoChatState::progress()` 的 `clients`——它唯一的写入口 `register_client`
    /// 挂在 linger 那台**根本没启动**的 `/auto-chat` 轮询服务上。于是无论开多少个
    /// Cursor 窗口，面板都停在「等待 Cursor 窗口上报」。所以这条走真 HTTP，
    /// 而不是直接调 `register_client`：断掉的正是中间那一段接线。
    #[test]
    fn the_hook_heartbeat_puts_the_window_on_the_panel() {
        let state = AutoChatState::default();
        let server = start_with(LingerBridge::default(), state.clone(), None, 0).unwrap();

        let res = post(
            server.port,
            "/linger-bridge/heartbeat",
            json!({
                "clientId": "cursor-window-1",
                "title": "state.rs - linger - Cursor",
                "url": "vscode-file://vscode-app/workbench.html",
                "workspacePaths": ["C:\\lcc\\workspace\\linger"],
                "focused": true,
            }),
        );
        assert_eq!(res["pollMs"], DEFAULT_POLL_MS);

        let client = state.progress()["clients"][0].clone();
        assert_eq!(client["clientId"], "cursor-window-1");
        assert_eq!(client["title"], "state.rs - linger - Cursor");
        assert_eq!(client["focused"], true);
        assert_eq!(client["workspacePaths"][0], "C:\\lcc\\workspace\\linger");
    }

    /// SSE 比第一拍心跳早两秒到，那两秒里窗口已经能收命令了，就该能被选中。
    #[test]
    fn the_command_channel_alone_already_puts_the_window_on_the_panel() {
        let bridge = LingerBridge::default();
        let state = AutoChatState::default();
        let server = start_with(bridge.clone(), state.clone(), None, 0).unwrap();
        let hook = spawn_fake_hook(server.port, "c1");

        for _ in 0..100 {
            if !state.progress()["clients"].as_array().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(state.progress()["clients"][0]["clientId"], "c1");

        // 收尾：fake hook 收到一条命令才会退出。
        let _ = bridge.send_command(
            "c1",
            "composer.getStatus",
            json!({}),
            Some(Duration::from_secs(3)),
        );
        hook.join().unwrap();
    }

    /// 面板是把 `location` 当 URL 解析、取 `folder=` 参数来算工作区名的，
    /// 而 hook 报的是 `workspacePaths`。拼错这条串，一排窗口就全叫「未识别工作区」，
    /// 长得一模一样，等于选不了。
    #[test]
    fn the_workspace_path_becomes_a_location_the_panel_can_parse() {
        let payloads = heartbeat_client_payloads(&json!({
            "clientId": "c1",
            "workspacePaths": ["C:\\lcc\\workspace\\hellome", "/home/me/proj"],
        }));
        assert_eq!(payloads.len(), 1, "经典窗口只有它自己这一条");
        let payload = &payloads[0];
        assert_eq!(
            payload["location"],
            "linger://window?folder=file%3A%2F%2F%2FC%3A%2Flcc%2Fworkspace%2Fhellome\
             &folder=file%3A%2F%2F%2Fhome%2Fme%2Fproj"
        );
        assert_eq!(payload["workspaceCount"], 0);
        assert_eq!(
            heartbeat_open_workspace_paths(&json!({
                "clientId": "c1",
                "workspacePaths": ["C:\\lcc\\workspace\\hellome", "/home/me/proj"],
            })),
            vec![
                "C:\\lcc\\workspace\\hellome".to_string(),
                "/home/me/proj".to_string()
            ]
        );

        // 没打开工作区的空窗口退回 hook 报的地址，但它自己仍要出现在列表里。
        let empty = &heartbeat_client_payloads(&json!({
            "clientId": "c2",
            "url": "vscode-file://vscode-app/workbench.html",
        }))[0];
        assert_eq!(empty["location"], "vscode-file://vscode-app/workbench.html");
        assert_eq!(empty["workspacePaths"].as_array().unwrap().len(), 0);
    }

    fn glass_heartbeat() -> Value {
        json!({
            "clientId": "cursor-window-g1",
            "title": "Cursor Agents",
            "url": "vscode-file://vscode-app/workbench.html",
            "workspacePaths": [],
            "focused": true,
            "composerCount": 50,
            "glass": true,
            "activeWorkspaceId": "aaaa1111",
            "workspaces": [
                { "id": "aaaa1111", "name": "linger", "path": "C:\\lcc\\workspace\\empty\\linger", "repoName": "movebrickschi/linger", "kind": "folder", "active": true, "materialized": true, "lastUsedAt": 100, "agents": 6, "pinned": false },
                { "id": "bbbb2222", "name": "xianyu-automatic-delivery", "path": "C:\\lcc\\workspace\\xianyu", "repoName": "movebrickschi/goofish-automatic-delivery", "kind": "folder", "active": false, "materialized": false, "lastUsedAt": 300.0 },
                { "id": "", "name": "坏条目", "path": "C:\\nope" },
                { "id": "cccc3333", "name": "", "path": "", "active": false },
            ],
        })
    }

    /// 目标 id 的拆合：`::` 之后是项目；经典窗口没有 `::`，原样返回。
    #[test]
    fn target_ids_round_trip_and_plain_client_ids_pass_through() {
        assert_eq!(
            target_id("cursor-window-g1", "aaaa1111"),
            "cursor-window-g1::aaaa1111"
        );
        assert_eq!(target_id("cursor-window-g1", ""), "cursor-window-g1");
        assert_eq!(
            split_target("cursor-window-g1::aaaa1111"),
            ("cursor-window-g1", Some("aaaa1111"))
        );
        assert_eq!(split_target("cursor-window-g1"), ("cursor-window-g1", None));
        assert_eq!(
            split_target("cursor-window-g1::"),
            ("cursor-window-g1", None)
        );
        assert_eq!(split_target(""), ("", None));
    }

    /// glass 窗口的心跳在面板注册表里变成「窗口本体（标了 workspaceCount）+ 每项目一条」：
    /// 项目条目的 `location` 用项目路径拼，面板照旧按 `folder=` 起名，一排按钮就是各个项目。
    #[test]
    fn a_glass_heartbeat_registers_one_panel_entry_per_project() {
        let payloads = heartbeat_client_payloads(&glass_heartbeat());
        assert_eq!(
            payloads.len(),
            4,
            "窗口本体 + 3 个有 id 的项目（坏条目丢弃）"
        );
        assert_eq!(
            heartbeat_open_workspace_paths(&glass_heartbeat()),
            vec![
                "C:\\lcc\\workspace\\empty\\linger".to_string(),
                "C:\\lcc\\workspace\\xianyu".to_string(),
            ]
        );
        assert_eq!(payloads[0]["clientId"], "cursor-window-g1");
        assert_eq!(payloads[0]["workspaceCount"], 3, "面板据此不列窗口本体");
        assert_eq!(
            payloads[0]["location"],
            "vscode-file://vscode-app/workbench.html"
        );

        assert_eq!(payloads[1]["clientId"], "cursor-window-g1::aaaa1111");
        assert_eq!(payloads[1]["title"], "linger");
        assert_eq!(
            payloads[1]["location"],
            "linger://window?folder=file%3A%2F%2F%2FC%3A%2Flcc%2Fworkspace%2Fempty%2Flinger"
        );
        assert_eq!(
            payloads[1]["workspacePaths"][0],
            "C:\\lcc\\workspace\\empty\\linger"
        );
        assert_eq!(payloads[1]["focused"], true, "窗口有焦点且是当前项目");
        assert_eq!(payloads[1]["workspaceCount"], 0);

        assert_eq!(payloads[2]["clientId"], "cursor-window-g1::bbbb2222");
        assert_eq!(payloads[2]["focused"], false, "窗口有焦点但不是当前项目");

        // 没名字没路径的项目：名字退回窗口标题，location 空、workspacePaths 空。
        assert_eq!(payloads[3]["title"], "Cursor Agents");
        assert_eq!(payloads[3]["location"], "");
        assert_eq!(payloads[3]["workspacePaths"].as_array().unwrap().len(), 0);

        // 窗口没焦点：所有项目条目都没焦点。
        let mut unfocused = glass_heartbeat();
        unfocused["focused"] = json!(false);
        let payloads = heartbeat_client_payloads(&unfocused);
        assert!(payloads.iter().all(|p| p["focused"] == false));
    }

    /// 手机端的目标清单：glass 窗口展开成每项目一条，`clientId` 是目标 id、名字 / 路径是项目的、
    /// 焦点只落在当前项目；排序焦点 → 当前 → 最近用过。经典窗口仍是一条，形状多几个为 null 的键。
    #[test]
    fn client_summaries_expand_a_glass_window_into_its_projects() {
        let bridge = LingerBridge::default();
        bridge.heartbeat(&glass_heartbeat());
        bridge.heartbeat(&json!({
            "clientId": "cursor-window-classic", "title": "hellome - Cursor",
            "workspacePaths": ["C:/w/hellome"], "focused": false, "composerCount": 2,
        }));
        let (_g1, _rx1) = bridge.register_sse("cursor-window-g1");
        let (_g2, _rx2) = bridge.register_sse("cursor-window-classic");

        let summaries = bridge.client_summaries();
        assert_eq!(
            summaries.len(),
            4,
            "3 个项目 + 1 个经典窗口；glass 窗口本体不单列"
        );

        let linger = &summaries[0];
        assert_eq!(
            linger["clientId"], "cursor-window-g1::aaaa1111",
            "有焦点的当前项目排第一"
        );
        assert_eq!(linger["windowClientId"], "cursor-window-g1");
        assert_eq!(linger["workspaceId"], "aaaa1111");
        assert_eq!(linger["title"], "linger");
        assert_eq!(linger["windowTitle"], "Cursor Agents");
        assert_eq!(
            linger["repoName"], "movebrickschi/linger",
            "Cursor 侧栏「Repositories」显示的名字随条目一起给"
        );
        assert_eq!(
            linger["workspacePaths"][0],
            "C:\\lcc\\workspace\\empty\\linger"
        );
        assert_eq!(linger["lingerManaged"], true, "本仓库装了 linger.mdc");
        assert_eq!(linger["focused"], true);
        assert_eq!(linger["active"], true);
        assert_eq!(linger["materialized"], true);
        assert_eq!(linger["composerCount"], 50);

        let xianyu = &summaries[1];
        assert_eq!(
            xianyu["clientId"], "cursor-window-g1::bbbb2222",
            "其余项目按 lastUsedAt 降序"
        );
        assert_eq!(xianyu["focused"], false);
        assert_eq!(xianyu["materialized"], false);
        assert_eq!(xianyu["lastUsedAt"], 300);

        // 剩下两条都没焦点、不是当前、lastUsedAt 为 0，只按 lastSeen 排——谁后报到谁在前，不钉死。
        let find = |id: &str| {
            summaries
                .iter()
                .find(|c| c["clientId"] == id)
                .cloned()
                .expect(id)
        };
        let nameless = find("cursor-window-g1::cccc3333");
        assert_eq!(
            nameless["title"], "Cursor Agents",
            "没名字的项目退回窗口标题"
        );
        assert_eq!(nameless["workspacePaths"].as_array().unwrap().len(), 0);
        assert_eq!(nameless["lingerManaged"], false, "没路径不算托管");

        let classic = find("cursor-window-classic");
        assert_eq!(classic["windowClientId"], "cursor-window-classic");
        assert!(classic["workspaceId"].is_null());
        assert_eq!(classic["repoName"], "");
        assert_eq!(classic["title"], "hellome - Cursor");
        assert_eq!(classic["workspacePaths"][0], "C:/w/hellome");
        assert_eq!(classic["lingerManaged"], false, "假路径没装规则");
        assert_eq!(classic["focused"], false);

        // 心跳有、SSE 没连的 glass 窗口一样不算在线。
        let offline = LingerBridge::default();
        offline.heartbeat(&glass_heartbeat());
        assert!(offline.client_summaries().is_empty());
    }

    #[test]
    fn normalize_group_key_matches_the_sidebar() {
        assert_eq!(
            normalize_group_key(r"C:\lcc\workspace\empty\linger\"),
            "c:/lcc/workspace/empty/linger"
        );
        assert_eq!(
            normalize_group_key("//?/C:/lcc/workspace/empty/linger"),
            "c:/lcc/workspace/empty/linger"
        );
        assert_eq!(normalize_group_key("  "), "");
        assert_eq!(
            normalize_group_key_folded("/private/tmp/Proj", false),
            "/private/tmp/proj"
        );
        assert_eq!(normalize_group_key_folded("/PRIVATE/tmp/Proj", true), "/tmp/proj");
        assert_eq!(normalize_group_key_folded("/private/var/log", true), "/var/log");
        assert_eq!(
            normalize_group_key_folded("/private/temporary", true),
            "/private/temporary"
        );
    }

    /// 组头「+」按归一路径找在线目标：同路径命中（含斜杠大小写）、不同路径 / 空路径不命中。
    #[test]
    fn resolve_client_for_workspace_picks_the_online_summary() {
        let bridge = LingerBridge::default();
        bridge.heartbeat(&glass_heartbeat());
        bridge.heartbeat(&json!({
            "clientId": "cursor-window-classic", "title": "hellome - Cursor",
            "workspacePaths": ["C:/w/hellome"], "focused": false, "composerCount": 2,
        }));
        let (_g1, _rx1) = bridge.register_sse("cursor-window-g1");
        let (_g2, _rx2) = bridge.register_sse("cursor-window-classic");

        assert_eq!(
            bridge
                .resolve_client_for_workspace(r"c:\lcc\workspace\empty\linger")
                .as_deref(),
            Some("cursor-window-g1::aaaa1111")
        );
        assert_eq!(
            bridge
                .resolve_client_for_workspace("C:/w/hellome")
                .as_deref(),
            Some("cursor-window-classic")
        );
        assert_eq!(
            bridge.resolve_client_for_workspace("C:/no/such/project"),
            None
        );
        assert_eq!(bridge.resolve_client_for_workspace(""), None);
        assert_eq!(bridge.resolve_client_for_workspace("   "), None);
    }

    /// 同一项目开着两个窗口时，手机点名的那个才是目标。点名的窗口不在这个项目上，就退回在线顺序的第一条。
    #[test]
    fn resolve_group_session_target_honors_the_selected_window() {
        let bridge = LingerBridge::default();
        bridge.heartbeat(&json!({
            "clientId": "cursor-window-a",
            "title": "hellome A",
            "workspacePaths": ["C:/w/hellome"],
            "focused": true,
            "composerCount": 1,
        }));
        bridge.heartbeat(&json!({
            "clientId": "cursor-window-b",
            "title": "hellome B",
            "workspacePaths": ["C:/w/hellome"],
            "focused": false,
            "composerCount": 1,
        }));
        let (_a, _rx_a) = bridge.register_sse("cursor-window-a");
        let (_b, _rx_b) = bridge.register_sse("cursor-window-b");

        let (fallback, _) =
            crate::commands::resolve_group_session_target(&bridge, "C:/w/hellome", None).unwrap();
        assert_eq!(fallback, "cursor-window-a");

        let (picked, raw) = crate::commands::resolve_group_session_target(
            &bridge,
            "C:/w/hellome",
            Some("cursor-window-b"),
        )
        .unwrap();
        assert_eq!(picked, "cursor-window-b");
        assert_eq!(raw.as_deref(), Some("C:/w/hellome"));

        let (elsewhere, _) = crate::commands::resolve_group_session_target(
            &bridge,
            "C:/w/hellome",
            Some("cursor-window-g1::aaaa1111"),
        )
        .unwrap();
        assert_eq!(elsewhere, "cursor-window-a");
    }

    /// 发往项目目标的命令走窗口的通道；只有 `composer.create` 把项目写进 `options.workspaceId`。
    #[test]
    fn send_command_routes_a_project_target_through_its_window_and_tags_create() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let hook = spawn_recording_hook(server.port, "c1", received.clone(), 2);
        for _ in 0..100 {
            if bridge.connected_clients().contains(&"c1".to_string()) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        bridge
            .send_command(
                "c1::ws-b",
                "composer.create",
                json!({ "text": "你好", "title": "t", "options": { "background": true } }),
                Some(Duration::from_secs(3)),
            )
            .unwrap();
        bridge
            .send_command(
                "c1::ws-b",
                "composer.stop",
                json!({ "composerId": "cmp-1" }),
                Some(Duration::from_secs(3)),
            )
            .unwrap();
        hook.join().unwrap();

        let frames = received.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["cmd"], "composer.create");
        assert_eq!(frames[0]["payload"]["options"]["workspaceId"], "ws-b");
        assert_eq!(
            frames[0]["payload"]["options"]["background"], true,
            "原有 options 保留"
        );
        assert_eq!(frames[0]["payload"]["text"], "你好");
        assert_eq!(frames[1]["cmd"], "composer.stop");
        assert!(
            frames[1]["payload"].get("options").is_none(),
            "stop 不需要也不该被塞 workspaceId"
        );

        // 没有 options 的 create 也得有地方放 workspaceId；经典目标不动 payload。
        let err = bridge
            .send_command(
                "ghost::ws",
                "composer.create",
                json!({ "text": "x" }),
                Some(Duration::from_millis(100)),
            )
            .unwrap_err();
        assert!(
            err.contains("ghost::ws"),
            "错误文案保留调用方原样的目标 id: {err}"
        );
    }

    /// 假 hook：连 SSE，收 `count` 条命令逐条回 ok，把收到的帧记下来。
    fn spawn_recording_hook(
        port: u16,
        client_id: &str,
        received: Arc<Mutex<Vec<Value>>>,
        count: usize,
    ) -> thread::JoinHandle<()> {
        let client_id = client_id.to_string();
        thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let req = format!(
                "GET /linger-bridge/events?clientId={client_id} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).unwrap();
            stream.flush().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut current_event = String::new();
            let mut seen = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    return;
                }
                let line = line.trim_end();
                if let Some(ev) = line.strip_prefix("event: ") {
                    current_event = ev.to_string();
                } else if let Some(data) = line.strip_prefix("data: ") {
                    if current_event == "command" {
                        let frame: Value = serde_json::from_str(data).unwrap();
                        let id = frame["id"].as_str().unwrap().to_string();
                        received.lock().unwrap().push(frame);
                        post(
                            port,
                            "/linger-bridge/command-result",
                            json!({ "id": id, "ok": true, "result": { "composerId": "cmp-1" } }),
                        );
                        seen += 1;
                        if seen >= count {
                            return;
                        }
                    }
                }
            }
        })
    }

    /// 心跳里没有 `workspaces`（经典窗口 / 老补丁）就是空表；有就按条解析，坏条目丢弃。
    #[test]
    fn heartbeat_workspaces_are_parsed_leniently() {
        assert!(heartbeat_workspaces(&json!({ "clientId": "c1" })).is_empty());
        assert!(heartbeat_workspaces(&json!({ "workspaces": "nope" })).is_empty());
        let parsed = heartbeat_workspaces(&glass_heartbeat());
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[0],
            HeartbeatWorkspace {
                id: "aaaa1111".into(),
                name: "linger".into(),
                path: "C:\\lcc\\workspace\\empty\\linger".into(),
                repo_name: "movebrickschi/linger".into(),
                active: true,
                materialized: true,
                last_used_at: 100,
            }
        );
        assert_eq!(parsed[1].last_used_at, 300, "浮点时间戳也认");
        assert_eq!(parsed[2].id, "cccc3333");
        assert!(!parsed[2].active && !parsed[2].materialized);
        assert_eq!(parsed[2].repo_name, "", "没报 repoName 就是空串");
    }

    #[test]
    fn unique_composer_name_from_the_reported_table() {
        let bridge = LingerBridge::default();
        let real = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let other = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        bridge.set_composer_state(&json!({
            "clientId": "c1",
            "composers": [
                { "composerId": real, "name": "对话分组问题" },
                { "composerId": "mcp-1-1", "name": "对话分组问题" },
                { "composerId": other, "name": "另一条" }
            ]
        }));
        assert_eq!(
            bridge
                .unique_composer_id_with_name("对话分组问题")
                .as_deref(),
            Some(real),
            "临时号同名不算"
        );
        assert_eq!(
            bridge.unique_composer_id_with_name("另一条").as_deref(),
            Some(other)
        );
        assert_eq!(bridge.unique_composer_id_with_name(""), None);
        bridge.set_composer_state(&json!({
            "clientId": "c2",
            "composers": [{ "composerId": other, "name": "对话分组问题" }]
        }));
        assert_eq!(
            bridge.unique_composer_id_with_name("对话分组问题"),
            None,
            "两条 UUID 同名不猜"
        );
        bridge.set_composer_state(&json!({
            "clientId": "c1",
            "composers": [{ "composerId": real, "name": "对话分组问题" }]
        }));
        bridge.set_composer_state(&json!({
            "clientId": "c2",
            "composers": [{ "composerId": real, "name": "对话分组问题" }]
        }));
        assert_eq!(
            bridge
                .unique_composer_id_with_name("对话分组问题")
                .as_deref(),
            Some(real),
            "同一 id 出现在两个窗口仍算一条"
        );
    }

    #[test]
    fn composer_live_merges_online_windows_and_honors_mode_override() {
        let bridge = LingerBridge::default();
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let b = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        bridge.set_composer_state(&json!({
            "clientId": "c1",
            "composers": [{
                "composerId": a,
                "unifiedMode": "chat",
                "generating": false,
                "pendingDecision": { "kind": "switch_mode", "bubbleId": "old", "title": "切", "allowReject": true }
            }]
        }));
        bridge.set_composer_state(&json!({
            "clientId": "c2",
            "composers": [{ "composerId": b, "unifiedMode": "plan", "generating": true }]
        }));
        assert_eq!(bridge.composer_live(), json!({}));

        let (_g1, _r1) = bridge.register_sse("c1");
        let live = bridge.composer_live();
        assert_eq!(live[a]["unifiedMode"], "chat");
        assert_eq!(live[a]["pendingDecision"]["sourceBubbleId"], "old");
        assert!(live.get(b).is_none());

        let (_g2, _r2) = bridge.register_sse("c2");
        let live = bridge.composer_live();
        assert_eq!(live[b]["unifiedMode"], "plan");
        assert_eq!(live[b]["generating"], true);

        bridge.note_set_mode(a, "plan");
        bridge.note_resolved(a, "old");
        bridge.note_set_model(
            a,
            json!({
                "modelName": "grok-4.6",
                "maxMode": true,
                "params": [{ "id": "effort", "value": "xhigh" }]
            }),
        );
        let live = bridge.composer_live();
        assert_eq!(live[a]["unifiedMode"], "plan");
        assert!(live[a]["pendingDecision"].is_null());
        assert_eq!(live[a]["modelConfig"]["modelName"], "grok-4.6");
        assert_eq!(live[a]["modelConfig"]["maxMode"], true);
        assert_eq!(live[a]["modelConfig"]["params"][0]["id"], "effort");
    }

    #[test]
    fn composer_state_is_tracked() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        post(
            server.port,
            "/linger-bridge/composer/state",
            json!({ "clientId": "c1", "composers": [{ "composerId": "x" }] }),
        );
        let snap = bridge.debug_snapshot();
        assert_eq!(snap["clients"][0]["clientId"], "c1");
    }

    #[test]
    fn composer_state_without_client_id_attaches_to_the_only_sse_window() {
        let bridge = LingerBridge::default();
        let server = start_with(bridge.clone(), AutoChatState::default(), None, 0).unwrap();
        let (_gen, _rx) = bridge.register_sse("c1");
        post(
            server.port,
            "/linger-bridge/composer/state",
            json!({
                "ts": 1,
                "composers": [{ "composerId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" }]
            }),
        );
        assert_eq!(
            bridge
                .client_for_composer("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
                .as_deref(),
            Some("c1")
        );
    }

    #[test]
    fn composer_state_without_client_id_is_dropped_when_two_windows_are_online() {
        let bridge = LingerBridge::default();
        let (_g1, _r1) = bridge.register_sse("c1");
        let (_g2, _r2) = bridge.register_sse("c2");
        bridge.set_composer_state(&json!({ "composers": [{ "composerId": "x" }] }));
        assert_eq!(bridge.client_for_composer("x"), None);
    }

    /// 手机「停止 / 新建会话」要知道对话在哪个窗口、哪些窗口在线：都只认连着 SSE 的。
    #[test]
    fn client_lookup_by_composer_and_client_summaries_only_count_sse_connected_windows() {
        let bridge = LingerBridge::default();
        bridge
            .set_composer_state(&json!({ "clientId": "c1", "composers": [{ "composerId": "x" }] }));
        bridge
            .set_composer_state(&json!({ "clientId": "c2", "composers": [{ "composerId": "y" }] }));
        bridge.heartbeat(&json!({
            "clientId": "c1", "title": "hellome - Cursor", "workspacePaths": ["C:/w/hellome"],
            "focused": true, "composerCount": 1
        }));
        bridge.heartbeat(
            &json!({ "clientId": "c2", "title": "other", "workspacePaths": [], "focused": false }),
        );

        // 心跳有、SSE 没连：一律不算在线。
        assert_eq!(bridge.client_for_composer("x"), None);
        assert!(bridge.client_summaries().is_empty());

        let (_gen, _rx) = bridge.register_sse("c1");
        assert_eq!(bridge.client_for_composer("x").as_deref(), Some("c1"));
        assert_eq!(bridge.client_for_composer("y"), None, "c2 没连 SSE");
        assert_eq!(bridge.client_for_composer("nope"), None);

        let summaries = bridge.client_summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0]["clientId"], "c1");
        assert_eq!(summaries[0]["title"], "hellome - Cursor");
        assert_eq!(summaries[0]["workspacePaths"][0], "C:/w/hellome");
        assert_eq!(summaries[0]["focused"], true);

        // 最近动过的对话：按 lastUpdatedAt 取最大；没上报时间的算 0；空表 / 未知窗口给 None。
        bridge.set_composer_state(&json!({ "clientId": "c1", "composers": [
            { "composerId": "old", "lastUpdatedAt": 100 },
            { "composerId": "newest", "lastUpdatedAt": 300.0 },
            { "composerId": "mid", "lastUpdatedAt": 200 },
            { "composerId": "" , "lastUpdatedAt": 999 },
            { "name": "no-id", "lastUpdatedAt": 998 },
        ] }));
        assert_eq!(bridge.latest_composer_of("c1").as_deref(), Some("newest"));
        assert_eq!(
            bridge.latest_composer_of("c2").as_deref(),
            Some("y"),
            "只有一条也算最近"
        );
        assert_eq!(bridge.latest_composer_of("nobody"), None);
    }

    const CID: &str = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";

    fn frame(bubbles: Value) -> Value {
        json!({ "ts": 1, "composerId": CID, "clientId": "win-1", "bubbles": bubbles, "done": false })
    }

    /// 首帧是整条对话的全量 dump：候选取的是**最后一条**用户气泡，也就是正在进行的这一轮。
    #[test]
    fn the_seed_candidate_is_the_last_user_bubble_of_the_frame() {
        let candidate = conversation_seed_candidate(&frame(json!([
            { "bubbleId": "b1", "type": 1, "text": "上一轮的问题" },
            { "bubbleId": "b2", "type": 2, "text": "上一轮的回答" },
            { "bubbleId": "b3", "type": 1, "text": "  帮我把登录页改成深色  " },
            { "bubbleId": "b4", "type": 2, "thinking": "让我看看…", "text": "" },
        ])))
        .expect("最后一条用户气泡应成为候选");
        assert_eq!(candidate.composer_id, CID);
        assert_eq!(candidate.client_id, "win-1");
        assert_eq!(
            candidate.text, "  帮我把登录页改成深色  ",
            "原话原样，标题截取交给预建方"
        );
        assert_eq!(candidate.created_ms, None, "这帧没带 createdAt");

        let stamped = conversation_seed_candidate(&json!({
            "ts": 1,
            "composerId": CID,
            "clientId": "win-1",
            "done": false,
            "bubbles": [{
                "bubbleId": "b1",
                "type": 1,
                "text": "再次启动前后端",
                "createdAt": "2026-09-09T06:00:00.000Z",
            }],
        }))
        .unwrap();
        assert_eq!(
            stamped.created_ms,
            crate::mirror::model::iso_utc_to_ms("2026-09-09T06:00:00.000Z")
        );

        // hook 透传的 type 可能是字串。
        let stringy = conversation_seed_candidate(&frame(json!([
            { "bubbleId": "b1", "type": "1", "text": "字串类型也认" },
        ])))
        .unwrap();
        assert_eq!(stringy.text, "字串类型也认");
        assert!(stringy.images.is_empty());
    }

    #[test]
    fn the_seed_candidate_loads_selected_images_from_disk() {
        let dir = std::env::temp_dir().join(format!(
            "linger-seed-images-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        std::fs::write(&png, b"foobar").unwrap();
        let path = png.to_string_lossy().into_owned();

        let candidate = conversation_seed_candidate(&frame(json!([{
            "bubbleId": "b1",
            "type": 1,
            "text": "看这张",
            "selectedImages": [{ "uuid": "s", "path": path }],
        }])))
        .expect("有图的用户气泡应成为候选");
        assert_eq!(candidate.text, "看这张");
        assert_eq!(candidate.images.len(), 1);
        assert_eq!(candidate.images[0]["name"], "shot.png");
        assert_eq!(candidate.images[0]["mimeType"], "image/png");
        assert_eq!(candidate.images[0]["data"], "Zm9vYmFy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 收尾帧、空帧、只有助手气泡、composerId 不是对话 id——都不该预建。
    #[test]
    fn frames_without_a_fresh_human_line_yield_no_candidate() {
        let mut done = frame(json!([{ "bubbleId": "b1", "type": 1, "text": "有话" }]));
        done["done"] = json!(true);
        assert_eq!(conversation_seed_candidate(&done), None, "热窗收尾帧");

        assert_eq!(
            conversation_seed_candidate(&frame(json!([]))),
            None,
            "无内容帧"
        );
        assert_eq!(
            conversation_seed_candidate(&frame(json!([
                { "bubbleId": "b1", "type": 2, "text": "只有助手在说" },
                { "bubbleId": "b2", "type": 2, "thinking": "…" },
            ]))),
            None,
            "没有用户气泡"
        );
        assert_eq!(
            conversation_seed_candidate(&frame(json!([
                { "bubbleId": "b1", "type": 1, "text": "   " },
            ]))),
            None,
            "用户气泡没有字"
        );

        let mut odd = frame(json!([{ "bubbleId": "b1", "type": 1, "text": "有话" }]));
        odd["composerId"] = json!("mcp-42-1");
        assert_eq!(
            conversation_seed_candidate(&odd),
            None,
            "不是 composerId 形状"
        );
        odd.as_object_mut().unwrap().remove("composerId");
        assert_eq!(conversation_seed_candidate(&odd), None, "没有 composerId");
    }

    /// 后台任务播报会以「用户气泡」出现，正文全是 `<timestamp>`/`<system_notification>`
    /// 脚手架——这一轮不是人发起的，不预建；也**不**回退到更早那句真人提问。
    #[test]
    fn a_scaffolding_only_user_bubble_does_not_seed_and_does_not_fall_back() {
        let notice = "<timestamp>2026-09-06 10:00</timestamp>\n<system_notification>后台任务完成</system_notification>\n<user_query>Briefly inform the user…</user_query>";
        assert_eq!(
            conversation_seed_candidate(&frame(json!([
                { "bubbleId": "b1", "type": 1, "text": "真人早先问的" },
                { "bubbleId": "b2", "type": 2, "text": "答过了" },
                { "bubbleId": "b3", "type": 1, "text": notice },
            ]))),
            None
        );
        // 脚手架旁边用户自己敲了一句：那句留下。
        let mixed = format!("{notice}\n顺便把测试也跑一下");
        let candidate = conversation_seed_candidate(&frame(json!([
            { "bubbleId": "b3", "type": 1, "text": mixed },
        ])))
        .unwrap();
        assert_eq!(candidate.text, "顺便把测试也跑一下");
    }

    #[test]
    fn a_lean_background_resume_scaffold_yields_the_composer_id() {
        let lean = "<timestamp>Friday, Sep 11, 2026, 10:57 AM (UTC+8)</timestamp>\n\
                    <user_query>Briefly inform the user about the task result and perform any follow-up actions (if needed). If there's no follow-ups needed, don't explicitly say that.</user_query>";
        assert_eq!(
            conversation_scaffold_composer_id(&frame(json!([
                { "bubbleId": "b1", "type": 1, "text": "真人早先问的" },
                { "bubbleId": "b2", "type": 2, "text": "答过了" },
                { "bubbleId": "b3", "type": 1, "text": lean },
            ])))
            .as_deref(),
            Some(CID)
        );
        assert_eq!(
            conversation_seed_candidate(&frame(json!([
                { "bubbleId": "b3", "type": 1, "text": lean },
            ]))),
            None
        );
        let mixed = format!("{lean}\n顺便把测试也跑一下");
        assert_eq!(
            conversation_scaffold_composer_id(&frame(json!([
                { "bubbleId": "b3", "type": 1, "text": mixed },
            ]))),
            None,
            "旁边真敲了一句就不是脚手架"
        );
        let candidate = conversation_seed_candidate(&frame(json!([
            { "bubbleId": "b3", "type": 1, "text": mixed },
        ])))
        .unwrap();
        assert_eq!(candidate.text, "顺便把测试也跑一下");
    }

    /// 门禁要知道对话来自哪个工作区：按窗口最近一次心跳的 `workspacePaths` 反查，不要求 SSE 在线。
    #[test]
    fn workspace_paths_come_from_the_windows_last_heartbeat() {
        let bridge = LingerBridge::default();
        assert!(bridge.workspace_paths_of("nobody").is_empty());
        bridge.heartbeat(&json!({
            "clientId": "win-1",
            "workspacePaths": ["C:\\lcc\\workspace\\hellome", "  ", "/home/me/proj"],
        }));
        assert_eq!(
            bridge.workspace_paths_of("win-1"),
            vec![
                "C:\\lcc\\workspace\\hellome".to_string(),
                "/home/me/proj".to_string()
            ]
        );
        bridge.heartbeat(&json!({ "clientId": "win-2", "url": "vscode-file://…" }));
        assert!(
            bridge.workspace_paths_of("win-2").is_empty(),
            "空窗口没有工作区"
        );
    }
}
