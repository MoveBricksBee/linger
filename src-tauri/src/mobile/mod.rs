//! 手机同步：局域网 HTTP+SSE 服务 + 内嵌手机 Web。
//!
//! 计划见 `docs/plans/2026-08-12-mobile-companion.md`（原设计）与
//! `docs/plans/2026-09-04-mobile-companion-on-main-with-project-groups.md`（搬回主干 + 按项目分组）。
//!
//! 桌面是数据的唯一权威，手机是远程视图：状态帧从 `bridge::emit_state` 那个唯一出帧口
//! 分发过来（按客户端视角裁剪，见 [`mobile_state_json`]），回复走与桌面完全同一段
//! `resolve_and_append`。服务只在用户开启「手机同步」后才 bind（`0.0.0.0`），
//! 未开启一律 403、token 不对一律 401。
//!
//! HTTP 解析的那几个纯函数复制自 `autochat/linger_bridge.rs`——那台是 cursor-patch
//! 依赖的生产通道，本轮不动它；两边共 150 行纯函数，先复制、要合并另起一轮。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::Manager;

use crate::session_autonomy::MobileNoticeTarget;
use crate::quota::chatgpt_reset;
use crate::store::{now_ms, Session, Store};
use crate::wait::WaitState;

mod desktop_repair;
pub(crate) mod git_branch;
pub mod push;
pub mod relay;
mod secure;
mod reply_receipts;
pub use relay::RelayConfig;

pub const DEFAULT_MOBILE_PORT: u16 = 7802;
/// 消息列表预览截多少个字符（按字符边界，别把多字节劈开）。
const PREVIEW_CHARS: usize = 120;
const PING_INTERVAL: Duration = Duration::from_secs(15);
/// 「推一条测试」延后多久发：留给用户把手机锁屏的时间。
const PUSH_TEST_DELAY: Duration = Duration::from_secs(5);

static SSE_GEN: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// 宿主抽象：服务线程对桌面数据面的全部依赖
// ---------------------------------------------------------------------------

type AccountAuthorization<'a> = parking_lot::ReentrantMutexGuard<'a, ()>;

/// 运行时由 [`TauriHost`] 从 AppHandle 取托管状态实现；测试用 DirectHost 直连
/// `Store` / `WaitState` / `MirrorRuntime`，不需要起 tauri。
pub trait MobileHost: Send + Sync + 'static {
    fn activation_block(&self) -> Option<crate::license::AccessBlock> {
        None
    }
    fn client_accounts<'a>(
        &self, _request: Value, _authorize: &dyn Fn() -> Result<AccountAuthorization<'a>, String>,
    ) -> Result<Value, String> {
        Err("此版本尚未提供客户端切号".into())
    }
    fn chatgpt_reset_credit(&self, _caller: chatgpt_reset::Caller, _request: chatgpt_reset::Request) -> Result<Value, String> {
        Err("此宿主未接入 ChatGPT 重置卡".into())
    }
    fn instructions(&self, _body: &Value) -> Result<Value, String> {
        Err("此版本尚未提供 Skill / Rule 目录".into())
    }
    fn session_autonomy(&self,_body:&Value)->Result<Value,String>{Err("session_autonomy_unavailable".into())}
    fn session_handoff(&self,_body:&Value)->Result<Value,String>{Err("session_handoff_unavailable".into())}
    fn workflows(&self,_method:&str,_body:&Value)->Result<Value,String>{Err("workflows_unavailable".into())}
    fn dev_teams(&self,_method:&str,_body:&Value)->Result<Value,String>{Err("team_mobile_unavailable".into())}
    fn unavailable_compose_workspaces(&self) -> Vec<String> {
        Vec::new()
    }
    fn state_json(&self, view: Option<&str>) -> Value;
    fn view_state_json(&self, view: Option<&str>, _known_history: Option<&str>) -> Value {
        self.state_json(view)
    }
    fn recent_history(&self, _session_id: &str, _allow_complete: bool) -> Option<Value> {
        None
    }
    /// Cheap send preflight. Runtime hosts can inspect just one stored binding
    /// instead of constructing a full UI state (git/status/quota overlays).
    fn reply_target_unbound(&self, session_id: &str) -> bool {
        self.state_json(None).get("sessions").and_then(Value::as_array)
            .and_then(|rows| rows.iter().find(|s| s["id"].as_str() == Some(session_id)))
            .is_some_and(|s| s["platform"] == "grok-bot" && s["botAgentId"].as_str().unwrap_or("").trim().is_empty())
    }
    fn reply(&self, session_id: &str, text: &str) -> Result<Value, String>;
    /// 带图的手机回复。默认宿主只接纯文本：有图就拒绝，免得测试替身把图悄悄丢掉。
    fn reply_with_images(
        &self,
        session_id: &str,
        text: &str,
        images: &[Value],
    ) -> Result<Value, String> {
        if !images.is_empty() {
            return Err("此宿主不支持图片".into());
        }
        self.reply(session_id, text)
    }
    /// Default keeps existing hosts compatible; production preserves this ID
    /// across direct delivery, the durable outbox, and SDK reconciliation.
    fn reply_with_delivery(&self,session_id:&str,text:&str,images:&[Value],_delivery_id:&str)->Result<Value,String>{
        self.reply_with_images(session_id,text,images)
    }
    fn recycle_generation(&self, _session_id: &str) -> u64 { 0 }
    fn guard_visible_session(&self, _session_id: &str) -> Result<(), String> { Ok(()) }
    fn chatgpt_lifecycle_revision(&self, _session: &str) -> u64 { 0 }
    fn guard_chatgpt_lifecycle(&self, _session: &str, _expected: u64) -> Result<(), String> { Ok(()) }
    fn chatgpt_lifecycle(&self, _session: &str, _action: &str, _revision: Option<u64>) -> Result<Value, String> {
        Err("此宿主不支持 ChatGPT 会话状态同步".into())
    }
    fn reply_at_generation(&self, session: &str, text: &str, images: &[Value], delivery: &str, _generation: u64) -> Result<Value, String> {
        self.reply_with_delivery(session, text, images, delivery)
    }
    fn reply_at_revision(&self, session: &str, text: &str, images: &[Value], delivery: &str, generation: u64, lifecycle: u64) -> Result<Value, String> {
        let _revision = crate::platforms::chatgpt_lifecycle::SendRevision::enter(lifecycle);
        self.reply_at_generation(session, text, images, delivery, generation)
    }
    fn reply_delivery_status(&self,_session_id:&str,_delivery_id:&str)->Option<Value>{None}
    fn cancelled_reply_delivery(&self, _session: &str, _id: &str) -> Option<Value> { None }
    fn restore_delivery_preview(&self, _session: &str, _id: &str, _text: &str, _images: &[Value]) -> bool { false }
    fn resume_chatgpt_task(&self,_session:&str,_pause:&str,_check:bool)->Result<Value,String>{Err("此宿主不支持继续任务".into())}
    fn chatgpt_task_recovery(&self,_body:&Value)->Result<Value,String>{Err("此宿主不支持自动换号续跑".into())}
    /// `tag` 是订阅者身份（`mobile:<clientId>`，与桌面的 `<窗口 label>:<来源>` 同一张表）。
    fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String>;
    fn mirror_unsubscribe(&self, tag: &str, composer_id: &str);
    fn mirror_snapshot(&self, composer_id: &str) -> Value;
    fn mirror_archive(&self, _session: &str, _request: &Value) -> Result<Value, String> {
        Err("此宿主不支持完整执行记录".into())
    }
    fn mirror_detail(&self, session: &str, _composer: &str) -> Result<Value, String> {
        self.mirror_archive(session, &json!({"kind":"snapshot"}))
    }
    /// 停止该会话当前回合（经 Cursor 补丁的 `composer.stop`，等待回复也能停）。
    /// 默认不支持：测试宿主没有 Cursor 可停。
    fn stop(&self, _session_id: &str, _turn: Option<&str>) -> Result<Value, String> {
        Err("此宿主不支持停止生成".into())
    }
    /// `ids` 空 = 停全部进行中；非空只停其中属于进行中的。默认不支持。
    fn stop_many(&self, _ids: &[String], _turns: Option<&serde_json::Map<String, Value>>) -> Result<Value, String> {
        Err("此宿主不支持停止生成".into())
    }
    /// 在线的 Cursor 窗口（手机「新建会话」选目标用）。默认空表。
    fn clients(&self) -> Vec<Value> {
        Vec::new()
    }
    /// 某个窗口的可选模型清单：桌面 `linger_list_models` 的形状（`{models, clientId, reason}`）
    /// 再加 `last`（该窗口最近一个对话的 `{composerId, modelName, maxMode, params}`，拿不到为 null）。
    fn models(&self, _client_id: &str) -> Value {
        json!({ "models": [], "clientId": "", "reason": "此宿主不支持模型清单", "last": null })
    }
    /// 在指定窗口新建对话并发出第一句；返回 `{ok, composerId, sessionId, clientId}`。默认不支持。
    fn compose(&self, _request: &ComposeRequest) -> Result<Value, String> {
        Err("此宿主不支持新建会话".into())
    }
    /// Grok Bot 桌面状态（运行 / CDP）。手机端展示与发送前提示用。默认空。
    fn grok_bot_status(&self) -> Value {
        json!({ "ok": false, "note": "此宿主不支持 Grok Bot" })
    }
    /// Bot Agent 列表（CDP / roster / 缓存）。与桌面 `linger_list_grok_bot_agents` 同源。
    fn grok_bot_agents(&self) -> Value {
        json!({ "ok": true, "agents": [], "source": "none", "note": "此宿主不支持 Grok Bot Agent" })
    }
    /// 在电脑端 Linger 里新建 grokbot 会话并绑定 Agent（不经 CDP 发送）。
    fn create_grok_bot_session(
        &self,
        _agent_id: &str,
        _agent_name: Option<&str>,
    ) -> Result<Value, String> {
        Err("此宿主不支持新建 Grok Bot 会话".into())
    }
    /// 在电脑端用 Grok CLI 新建会话。`cwd` 必须是已有项目目录。
    fn create_grok_cli_session(&self, _cwd: &str, _model: &str) -> Result<Value, String> {
        Err("此宿主不支持新建 Grok 会话".into())
    }
    fn create_claude_session(&self, _cwd: &str) -> Result<Value, String> {
        Err("此宿主不支持新建 Claude 会话".into())
    }
    fn create_kiro_session(&self, _cwd: &str, _model: &str, _effort: &str) -> Result<Value, String> {
        Err("此宿主不支持新建 Kiro 会话".into())
    }
    fn create_kiro_ide_session(&self, _cwd: &str) -> Result<Value, String> {
        Err("此宿主不支持新建 Kiro IDE 会话".into())
    }
    fn create_chatgpt_session(&self, _cwd: &str, _model: &str, _effort: &str, _params: Option<&Value>) -> Result<Value, String> {
        Err("此宿主不支持新建 ChatGPT 会话".into())
    }
    fn create_chatgpt_session_with_transport(&self, cwd: &str, model: &str, effort: &str, params: Option<&Value>, transport: Option<&str>) -> Result<Value, String> {
        match crate::platforms::chatgpt_native::transport(transport)? {
            "desktop" => self.create_chatgpt_session(cwd, model, effort, params),
            _ => Err("此宿主不支持静默后台通道".into()),
        }
    }
    fn warm_chatgpt_first_reply(&self, _session_id: &str) {}
    fn chatgpt_models(&self) -> Result<Value, String> {
        Err("此宿主不支持 ChatGPT 模型".into())
    }
    fn chatgpt_models_with_transport(&self, _transport: Option<&str>) -> Result<Value, String> { self.chatgpt_models() }
    fn claude_models(&self) -> Value { json!({"ok":false,"models":[],"modes":[],"error":"此宿主不支持 Claude 模型"}) }
    fn kiro_models(&self) -> Value { json!({"ok":false,"models":[],"error":"此宿主不支持 Kiro 模型"}) }
    fn chatgpt_threads(&self) -> Value {
        json!({ "ok": false, "threads": [], "note": "此宿主不支持 ChatGPT 线程" })
    }
    fn create_antigravity_session(&self, _cwd: &str, _model: Option<&str>) -> Result<Value, String> {
        Err("此宿主不支持新建 Antigravity 会话".into())
    }
    fn chatgpt_environment(&self) -> Result<Value, String> {
        Err("此宿主不支持 ChatGPT 连接检查".into())
    }
    fn repair_chatgpt(&self, _confirm_restart: bool) -> Result<Value, String> {
        Err("此宿主不支持 ChatGPT 连接修复".into())
    }
    fn antigravity_environment(&self) -> Result<Value, String> {
        Err("此宿主不支持检查 Antigravity 连接".into())
    }
    fn repair_antigravity(&self, _confirm_restart: bool) -> Result<Value, String> {
        Err("此宿主不支持修复 Antigravity 连接".into())
    }
    fn antigravity_quota_refresh(&self) -> Result<Value, String> {
        Err("此宿主不支持刷新 Antigravity 额度".into())
    }
    fn antigravity_models(&self) -> Value {
        json!({ "ok": true, "models": [] })
    }
    fn antigravity_summaries(&self) -> Value {
        json!({ "ok": false, "summaries": [], "note": "此宿主不支持 Antigravity 会话" })
    }
    /// 在该项目的在线 Cursor 窗口里建一条空草稿，不提交。与桌面组头加号同一段。
    /// `client_id` 是手机上选中的窗口；空则按项目挑一个在线窗口。
    fn create_cursor_group_session(
        &self,
        _workspace: &str,
        _client_id: Option<&str>,
    ) -> Result<Value, String> {
        Err("此宿主不支持在项目里新建会话".into())
    }
    /// 删除（= 移入回收站）一批会话并撤掉它们名下的等待，与桌面 `delete_session` 同一段。
    /// 返回真删掉的 id（store 里没有的跳过）。默认不支持：宿主有 Store + WaitState 时用
    /// [`crate::commands::recycle_sessions`] 实现。
    fn delete_sessions(&self, _ids: &[String], _state: &MobileState, _skip: bool) -> Result<crate::commands::RecycledSessions, String> {
        Err("此宿主不支持删除会话".into())
    }
    fn list_recycled_sessions(&self) -> Value { json!([]) }
    fn restore_recycled_session(&self, _id: &str) -> Result<bool, String> {
        Err("此宿主不支持恢复会话".into())
    }
    fn session_link_states(&self, _ids: &BTreeSet<&str>) -> Value { json!({}) }
    /// 手机自动回复。只改某一场的开关、时长、那句话和等待秒数，另加草稿标记。默认不支持。
    fn update_busy_auto(&self, _body: &Value) -> Result<Value, String> {
        Err("此宿主不支持忙碌代回".into())
    }
    /// Soft-delete every Grok Bot session in one sidebar agent group (batch trash).
    /// Same path as desktop `linger_delete_grok_bot_agent_group`.
    fn delete_grok_bot_agent_group(
        &self,
        _agent_id: &str,
        _unbound: bool,
        _state: &MobileState,
        _skip: bool,
    ) -> Result<Value, String> {
        Err("此宿主不支持删除 Grok Bot 分组".into())
    }
    /// 把当前会话切到 Cursor 的 Agent / Plan / Ask。默认不支持：测试宿主没有补丁。
    fn set_mode(&self, _session_id: &str, _mode: &str) -> Result<Value, String> {
        Err("此宿主不支持切换模式".into())
    }
    /// Grok 会话的模式 id 不走 Cursor 的 agent/plan/ask 归一。默认不是 Grok。
    fn is_grok_session(&self, _session_id: &str) -> bool {
        false
    }
    /// Claude / ChatGPT 的目录 id 同样不收成 Cursor 的 agent。测试宿主只认前缀。
    fn keeps_raw_mode(&self, session_id: &str) -> bool {
        self.is_grok_session(session_id)
            || crate::platforms::acp_cli::spec_for_id(session_id).is_some()
            || crate::platforms::is_chatgpt_id(session_id)
            || crate::platforms::is_antigravity_id(session_id)
    }
    /// 新建 Grok 会话时可选的模型和档位。不依赖已经存在的会话。
    fn grok_models(&self) -> Value {
        crate::commands::grok_compose_models()
    }
    /// 当前会话的模型和推理档位，以及可选清单。默认不支持。
    fn session_model(&self, _session_id: &str) -> Result<Value, String> {
        Err("此宿主不支持切换模型".into())
    }
    /// 改当前会话的模型或推理档位。Cursor 走 `composer.setModel`，Grok 走已绑定的 ACP。
    fn set_session_model(
        &self,
        _session_id: &str,
        _model: &str,
        _effort: &str,
        _max_mode: bool,
        _model_params: Option<&Value>,
    ) -> Result<Value, String> {
        Err("此宿主不支持切换模型".into())
    }
    /// 桌面 `composerLive` 原表。默认空：测试帧不带这个字段，旧断言不炸。
    fn composer_live(&self) -> Value {
        json!({})
    }
    fn resolve_decision(&self, _session: &str, _request: &str, _kind: &str, _action: &str, _answers: Option<&Value>) -> Result<Value, String> {
        Err("此宿主不支持处理决策".into())
    }
    /// 快捷指令。默认还在读：测试宿主没有账号同步。桌面宿主覆盖成真正的列表。
    fn quick_commands(&self, method: &str, _body: &Value) -> (u16, Value) {
        if method == "POST" {
            return (409, json!({ "ok": false, "pending": true }));
        }
        (
            200,
            json!({ "ok": true, "pending": true, "updatedAt": 0, "commands": [] }),
        )
    }
}

/// 手机「新建会话」的入参。`model` 空 = 不指定（沿用窗口当前模型）。
/// `model_params` 是该模型的旋钮取值（thinking / fast / effort / context…），`(id, value)`，
/// 值一律字符串——布尔在 Cursor 那边也是 `"true"` / `"false"`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposeRequest {
    pub client_id: String,
    pub text: String,
    pub model: String,
    pub max_mode: bool,
    pub model_params: Vec<(String, String)>,
    /// Cursor `unifiedMode`：`agent` / `plan` / `chat`。缺省与非法都是 `agent`。
    pub mode: String,
    /// 第一句附带的图片。空文本可以只发图。形状与 `POST /api/reply` 的 `images` 相同。
    pub images: Vec<Value>,
}

impl ComposeRequest {
    fn from_body(body: &Value) -> Result<ComposeRequest, String> {
        let images = phone_reply_images(body)?;
        let text = body
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if text.is_empty() && images.is_empty() {
            return Err("missing text".into());
        }
        // 窗口必须由用户明确选：手机上没有「不限窗口」这一说，缺了就是协议用错，
        // 不能退回「随便挑一个在线窗口」把对话开进别的项目。
        let client_id = body
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if client_id.is_empty() {
            return Err("missing clientId".into());
        }
        // 形状不对的条目直接丢：Cursor 只认 {id: string, value: string}，混进一个非字符串值
        // 整组参数会被它判无效。
        let model_params = body
            .get("modelParams")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.as_str()?.trim();
                        let value = item.get("value")?.as_str()?;
                        (!id.is_empty()).then(|| (id.to_string(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ComposeRequest {
            client_id: client_id.to_string(),
            text: text.to_string(),
            model: body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            max_mode: body
                .get("maxMode")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            model_params,
            mode: crate::autochat::normalize_composer_mode(
                body.get("mode").and_then(Value::as_str),
            ),
            images,
        })
    }
}

/// 从 `composer.getStatus` 带出的 composer 头里抠模型配置，形状与补丁写入时一致：
/// `modelConfig { modelName, maxMode, selectedModels[0].parameters[{id,value}] }`。
/// 抠不出模型名就是 None——「上一个会话的设置」拿不到时手机退回自己记住的。
pub(crate) fn model_config_of(status: &Value) -> Option<Value> {
    let config = status.get("modelConfig")?;
    let window = crate::commands::global_db_path()
        .ok()
        .as_ref()
        .and_then(|db| crate::commands::read_window_default_model(db));
    crate::commands::resolve_composer_model(config, window.as_ref())
}

/// 新对话的标题：第一句的首行，截到 40 个字符——Cursor 那边也会按首句起名，
/// 这里只是让手机列表在 agent 第一次回来之前就有个能认的名字。
pub(crate) fn compose_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("新会话");
    let mut title: String = line.chars().take(40).collect();
    if line.chars().count() > 40 {
        title.push('…');
    }
    title
}

/// glass 首轮提交时工作区规则常常还没进上下文。发给 Cursor 的文本在用户原话后
/// 空一行再跟一句短指令，逼这一轮调 `wait_for_user_input`。手机气泡 / 标题仍用原话。
const COMPOSE_WAIT_HINT: &str =
    "本轮请把完整回复放进 linger 的 wait_for_user_input（message），不要只在 Cursor 聊天里写完就停。";

pub(crate) fn compose_cursor_text(user: &str) -> String {
    let body = user.trim();
    if body.is_empty() {
        COMPOSE_WAIT_HINT.to_string()
    } else {
        format!("{body}\n\n{COMPOSE_WAIT_HINT}")
    }
}

/// 对话流 / 库回灌的用户正文末尾若带着首轮指令，剥掉后再落 Linger。
/// 只剥后缀：正文中间碰巧出现这句不动。
pub(crate) fn strip_compose_wait_hint(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed == COMPOSE_WAIT_HINT {
        return String::new();
    }
    if let Some(rest) = trimmed.strip_suffix(COMPOSE_WAIT_HINT) {
        return rest.trim_end().to_string();
    }
    text.to_string()
}

/// 在 agent 第一次回来之前就**预建** Linger 会话：新身份下 Session.id 就是 composerId，
/// agent 之后调 `wait_for_user_input` 会落到同一条上；用户此刻就能在列表里看到它（带自己
/// 那句、盖好项目章、标成「回复中」）。手机新建对话与 Cursor 对话流预建
/// （`bridge::seed_session_from_stream`）共用这一个入口。
///
/// 标题是占位（`title_provisional`）：等 agent 第一条等待带 `title` 来顶掉，否则
/// `apply_wait_title` 会把它当成用户改过名、永远不动。
///
/// **会话已存在就什么都不做**（返回 `Ok(false)`）：手机 `composer.create` 返回与对话流首帧
/// 谁先到不确定，两边都想预建同一条；不设这道门就会把用户那句追加两遍。
pub(crate) fn seed_composed_session(
    store: &Store,
    wait: &WaitState,
    composer_id: &str,
    text: &str,
    images: &[Value],
    workspace: Option<&str>,
) -> Result<bool, String> {
    if store.knows_session(composer_id) {
        return Ok(false);
    }
    let text = strip_compose_wait_hint(text);
    let body = crate::wait::markdown_body_with_images(&text, images);
    store.op_append_message(composer_id, "user".into(), body, true)?;
    store.op_set_provisional_title(composer_id, compose_title(&text))?;
    if let Some(workspace) = workspace {
        store.op_restamp_workspace(composer_id, workspace)?;
    }
    // 刚提交出去 = agent 开始干活：点亮「回复中」，手机列表与镜像入口立刻有状态。
    wait.note_composer_activity(composer_id, composer_id, now_ms());
    Ok(true)
}

/// 侧栏组头「+」：空草稿预建。没有用户气泡、不点亮「回复中」。
pub(crate) fn seed_draft_session(
    store: &Store,
    composer_id: &str,
    workspace: Option<&str>,
) -> Result<bool, String> {
    if store.knows_session(composer_id) {
        return Ok(false);
    }
    if !store.op_upsert_empty_session(composer_id)? {
        return Ok(false);
    }
    store.op_set_provisional_title(composer_id, compose_title(""))?;
    if let Some(workspace) = workspace {
        store.op_restamp_workspace(composer_id, workspace)?;
    }
    store.op_mark_seed_pending(composer_id, now_ms())?;
    if !crate::workflows::runtime::creating_step_session() {
        store.op_set_active(Some(composer_id.to_string()))?;
    }
    Ok(true)
}

/// 用户点名的项目路径：目录真实存在就归一。不再要求 `.cursor/` 或 Cursor 最近工作区——
/// 那是挡假 cwd 的；选中的 glass 项目不是假 cwd。
pub(crate) fn compose_selected_workspace_path(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let path = std::path::Path::new(trimmed);
    path.is_dir().then(|| crate::commands::normalize_path(path))
}

/// 没装规则就写入（与电脑端「写入规则」同一函数）。已装则不动。
/// 返回是否刚写过。写失败整单失败，调用方不得再 create。
pub(crate) fn ensure_compose_workspace_rule(workspace: &str) -> Result<bool, String> {
    if crate::commands::rule_is_installed(workspace) {
        return Ok(false);
    }
    crate::commands::write_rules_for_workspace(workspace)?;
    crate::commands::invalidate_workspace_state_cache();
    Ok(true)
}

/// 盖章：对话级反查优先；否则用选中路径。
pub(crate) fn compose_stamp_workspace(composer_id: &str, selected: Option<&str>) -> Option<String> {
    crate::commands::composer_workspace_path(composer_id)
        .or_else(|| selected.filter(|s| !s.is_empty()).map(str::to_string))
}

/// 先写规则再跑 `create`。`create` 是闭包，单测能断言顺序。
pub(crate) fn compose_after_ensuring_rule<T>(
    selected_raw: Option<&str>,
    create: impl FnOnce() -> Result<T, String>,
) -> Result<(T, Option<String>, bool), String> {
    let selected = compose_selected_workspace_path(selected_raw);
    let wrote = match selected.as_deref() {
        Some(path) => ensure_compose_workspace_rule(path)?,
        None => false,
    };
    let created = create()?;
    Ok((created, selected, wrote))
}

pub struct TauriHost(pub tauri::AppHandle);

impl TauriHost {
    fn mirror(&self) -> Option<tauri::State<'_, Arc<crate::mirror::MirrorRuntime>>> {
        use tauri::Manager;
        self.0.try_state::<Arc<crate::mirror::MirrorRuntime>>()
    }
}

impl MobileHost for TauriHost {
    fn activation_block(&self) -> Option<crate::license::AccessBlock> {
        self.0.state::<Arc<crate::license::LicenseGate>>().access_block()
    }

    fn grok_models(&self) -> Value {
        use tauri::Manager;
        crate::commands::grok_compose_models_for_accounts(&self.0.state::<Store>())
    }

    fn client_accounts<'a>(
        &self, request: Value, authorize: &dyn Fn() -> Result<AccountAuthorization<'a>, String>,
    ) -> Result<Value, String> {
        crate::client_accounts::handle_checked_with_running(
            &self.0.state::<Store>(),
            request,
            false,
            authorize,
            &|id| self.0.state::<WaitState>().is_replying(id),
        )
    }
    fn chatgpt_reset_credit(&self, caller: chatgpt_reset::Caller, request: chatgpt_reset::Request) -> Result<Value, String> {
        chatgpt_reset::request(self.0.state::<Store>().dir().to_owned(), caller, request)
    }
    fn instructions(&self, body: &Value) -> Result<Value, String> {
        crate::instructions::request(&self.0.state::<Store>(), body)
    }
    fn session_autonomy(&self,body:&Value)->Result<Value,String>{crate::session_autonomy_runtime::request(&self.0,body.clone())}
    fn session_handoff(&self,body:&Value)->Result<Value,String>{crate::session_handoff::mobile_request(&self.0,body)}
    fn workflows(&self,method:&str,body:&Value)->Result<Value,String>{crate::workflows::commands::mobile(&self.0,method,body)}
    fn dev_teams(&self,method:&str,body:&Value)->Result<Value,String>{crate::dev_teams::mobile::handle(&self.0,method,body)}
    fn unavailable_compose_workspaces(&self) -> Vec<String> {
        unavailable_compose_workspaces(&self.0.state::<Store>())
    }
    fn state_json(&self, view: Option<&str>) -> Value {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        mobile_state_json(&store, &wait, view)
    }

    fn recent_history(&self, session_id: &str, allow_complete: bool) -> Option<Value> {
        stored_recent_history(&self.0.state::<Store>(), session_id, allow_complete)
    }

    fn view_state_json(&self, view: Option<&str>, known_history: Option<&str>) -> Value {
        mobile_view_state(&self.0.state::<Store>(), &self.0.state::<WaitState>(), view, known_history)
    }

    fn reply_target_unbound(&self, session_id: &str) -> bool {
        use tauri::Manager;
        self.0.state::<Store>().read(|data| data.sessions.sessions.iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| session.extra.get("platform").and_then(Value::as_str) == Some("grok-bot")
                && session.extra.get("botAgentId").and_then(Value::as_str).unwrap_or("").trim().is_empty()))
    }

    fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
        self.reply_with_images(session_id, text, &[])
    }

    fn quick_commands(&self, method: &str, body: &Value) -> (u16, Value) {
        use tauri::Manager;
        let qc = self.0.state::<std::sync::Arc<crate::quick_commands::QuickCommands>>();
        if method == "POST" {
            return qc.api_post(body);
        }
        (200, qc.api_get())
    }

    fn reply_with_images(
        &self,
        session_id: &str,
        text: &str,
        images: &[Value],
    ) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        crate::session_list::guard_visible(&store, session_id)?;
        let _activity = store.reserve_reply(session_id, None)?;
        let wait = self.0.state::<WaitState>();
        let bridge = self.0.state::<crate::autochat::LingerBridge>();
        crate::commands::resolve_phone_reply(
            &store,
            &wait,
            &bridge,
            session_id,
            text.to_string(),
            images.to_vec(),
        )
    }

    fn reply_with_delivery(&self,session_id:&str,text:&str,images:&[Value],delivery_id:&str)->Result<Value,String>{
        self.reply_at_generation(session_id, text, images, delivery_id, self.recycle_generation(session_id))
    }

    fn recycle_generation(&self, session_id: &str) -> u64 {
        self.0.state::<Store>().read(|data| data.sessions.recycle_generation(session_id))
    }

    fn guard_visible_session(&self, session_id: &str) -> Result<(), String> {
        crate::session_list::guard_visible(&self.0.state::<Store>(), session_id)
    }

    fn chatgpt_lifecycle_revision(&self, session: &str) -> u64 {
        crate::platforms::chatgpt_lifecycle::revision(&self.0.state::<Store>(), session)
    }

    fn guard_chatgpt_lifecycle(&self, session: &str, expected: u64) -> Result<(), String> {
        crate::platforms::chatgpt_lifecycle::guard_queued(&self.0.state::<Store>(), &self.0.state::<WaitState>(), session, expected)
    }

    fn chatgpt_lifecycle(&self, session: &str, action: &str, revision: Option<u64>) -> Result<Value, String> {
        crate::platforms::chatgpt_lifecycle::request(&self.0.state::<Store>(), &self.0.state::<WaitState>(), session, action, revision)
    }

    fn reply_at_generation(&self, session_id: &str, text: &str, images: &[Value], delivery_id: &str, generation: u64) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        crate::session_list::guard_visible(&store, session_id)?;
        let _activity = store.reserve_reply(session_id, Some(generation))?;
        crate::commands::resolve_phone_reply_with_delivery(&store,&self.0.state::<WaitState>(),
            &self.0.state::<crate::autochat::LingerBridge>(),session_id,text.to_owned(),images.to_vec(),Some(delivery_id))
    }
    fn reply_delivery_status(&self,session_id:&str,delivery_id:&str)->Option<Value>{
        use tauri::Manager;
        let store=self.0.state::<Store>();
        crate::session_list::guard_visible(&store, session_id).ok()?;
        crate::commands::read_reply_delivery_status(&store,&self.0.state::<WaitState>(),session_id,delivery_id)
    }

    fn cancelled_reply_delivery(&self, session: &str, id: &str) -> Option<Value> {
        let store = self.0.state::<Store>();
        crate::session_list::guard_visible(&store, session).ok()?;
        crate::platforms::grok_bot::cancelled_delivery(&store, session, id)
    }

    fn restore_delivery_preview(&self, session: &str, id: &str, text: &str, images: &[Value]) -> bool {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        crate::session_list::guard_visible(&store, session).is_ok()
            && crate::commands::session_is_antigravity(&store, session)
            && crate::platforms::antigravity_desktop::restore_delivery_preview(&store, session, id, text, images)
    }

    fn resume_chatgpt_task(&self,session:&str,pause:&str,check:bool)->Result<Value,String>{
        use tauri::Manager;
        crate::platforms::chatgpt_resume::resume(&self.0.state::<Store>(),&self.0.state::<WaitState>(),
            session,pause,check,crate::platforms::chatgpt_desktop::SendOrigin::Phone)
    }

    fn chatgpt_task_recovery(&self,body:&Value)->Result<Value,String>{
        use tauri::Manager;
        crate::platforms::chatgpt_native::task_recovery::control(
            &self.0.state::<Store>(),
            &self.0.state::<WaitState>(),
            Some(self.0.clone()),
            body,
        )
    }

    fn update_busy_auto(&self, body: &Value) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        crate::busy_auto::apply_phone(&store, &wait, Some(&self.0), body)
    }

    fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
        self.guard_visible_session(composer_id)?;
        let store = self.0.state::<Store>();
        crate::platforms::chatgpt_lifecycle::guard_history(&store, composer_id)?;
        let runtime = self
            .mirror()
            .ok_or_else(|| "过程镜像不可用（定位不到 Cursor 全局库）".to_string())?;
        runtime.start();
        let antigravity = crate::commands::session_is_antigravity(&self.0.state::<Store>(), composer_id);
        let acp = crate::platforms::acp_cli::mirror_runtime_for_session(&self.0.state::<Store>(), composer_id);
        if antigravity || acp.is_some() { runtime.register_external_source(composer_id); }
        crate::platforms::grok::prepare_external_mirror(&self.0, composer_id);
        let chatgpt = crate::platforms::chatgpt_mirror::prepare(&self.0, &runtime, composer_id);
        let snap = runtime.subscribe(composer_id, tag);
        if chatgpt { crate::platforms::chatgpt_mirror::replay(&self.0, &runtime, composer_id); }
        crate::platforms::grok::runtime_for_id(composer_id).replay_into(&runtime, composer_id);
        if let Some(acp) = acp.as_ref() {
            acp.replay_into(&runtime, composer_id);
        }
        if crate::platforms::is_chatgpt_id(composer_id) {
            crate::platforms::chatgpt_desktop::replay_into(&runtime, composer_id);
        }
        if antigravity {
            crate::platforms::antigravity_desktop::prepare_mirror(&self.0, &runtime, composer_id);
        }
        let snapshot = if crate::platforms::grok::mirror_is_memory(composer_id)
            || chatgpt
            || acp.is_some()
            || crate::platforms::is_chatgpt_id(composer_id)
            || antigravity
        {
            runtime.snapshot(composer_id)
        } else {
            snap
        };
        if let Err(error) = crate::platforms::chatgpt_lifecycle::guard_history(&store, composer_id) {
            runtime.forget(composer_id);
            return Err(error);
        }
        Ok(snapshot)
    }

    fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
        if let Some(runtime) = self.mirror() {
            runtime.unsubscribe(composer_id, tag);
        }
    }

    fn mirror_snapshot(&self, composer_id: &str) -> Value {
        if self.guard_visible_session(composer_id).is_err() { return json!({}); }
        let store = self.0.state::<Store>();
        let deleted = || crate::platforms::chatgpt_lifecycle::is_deleted(&store, composer_id);
        if !deleted() {
            if let Some(runtime) = self.mirror() {
                let snapshot = runtime.snapshot(composer_id);
                if !deleted() { return snapshot; }
            }
        }
        json!({ "composerId": composer_id, "order": [], "steps": [], "subscribed": false })
    }

    fn mirror_archive(&self, session: &str, request: &Value) -> Result<Value,String> {
        self.guard_visible_session(session)?;
        crate::commands::mirror_presentation_query(&self.0, session, request)
    }

    fn mirror_detail(&self, session: &str, composer: &str) -> Result<Value, String> {
        self.guard_visible_session(session)?;
        if crate::commands::session_is_chatgpt(&self.0.state::<Store>(), session) {
            return self.mirror_archive(session, &json!({"kind":"snapshot"}));
        }
        // This read must also work before SSE reconnects. A private short-lived
        // subscription cannot take over (or leak) the phone's live subscription.
        let tag = crate::store::gen_id("mobile-detail:");
        let snapshot = self.mirror_subscribe(&tag, composer);
        self.mirror_unsubscribe(&tag, composer);
        snapshot
    }

    /// 停止 = 与 Cursor 停止按钮同一条路（补丁 `composer.stop` + 静默撤 wait）。
    /// 等待回复与回复中都能停。
    fn stop(&self, session_id: &str, turn: Option<&str>) -> Result<Value, String> {
        use tauri::Manager;
        self.guard_visible_session(session_id)?;
        crate::commands::stop_session_and_close(
            &self.0.state::<crate::store::Store>(),
            &self.0.state::<WaitState>(),
            &self.0.state::<crate::autochat::LingerBridge>(),
            session_id,
            turn,
        )
    }

    fn stop_many(&self, ids: &[String], turns: Option<&serde_json::Map<String, Value>>) -> Result<Value, String> {
        use tauri::Manager;
        crate::commands::stop_sessions_and_close(
            &self.0.state::<crate::store::Store>(),
            &self.0.state::<WaitState>(),
            &self.0.state::<crate::autochat::LingerBridge>(),
            ids.to_vec(),
            turns,
        )
    }

    fn clients(&self) -> Vec<Value> {
        use tauri::Manager;
        let mut rows = self
            .0
            .state::<crate::autochat::LingerBridge>()
            .client_summaries();
        attach_client_branches(&mut rows);
        rows
    }

    fn is_grok_session(&self, session_id: &str) -> bool {
        use tauri::Manager;
        crate::commands::session_is_grok_cli(&self.0.state::<crate::store::Store>(), session_id)
    }

    fn keeps_raw_mode(&self, session_id: &str) -> bool {
        use tauri::Manager;
        let store = self.0.state::<crate::store::Store>();
        self.is_grok_session(session_id)
            || crate::commands::session_acp_spec(&store, session_id).is_some()
            || crate::commands::session_is_chatgpt(&store, session_id)
            || crate::commands::session_is_antigravity(&store, session_id)
    }

    fn set_mode(&self, session_id: &str, mode: &str) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<crate::store::Store>();
        if self.is_grok_session(session_id) {
            return crate::commands::set_grok_session_mode(&store, session_id, mode);
        }
        if crate::commands::session_acp_spec(&store, session_id).is_some()
            || crate::commands::session_is_chatgpt(&store, session_id)
            || crate::commands::session_is_antigravity(&store, session_id)
              || crate::commands::session_is_grok_bot(&store, session_id)
        {
            return crate::commands::set_owned_session_mode(&store, session_id, mode);
        }
        crate::commands::set_composer_mode(
            &self.0.state::<crate::autochat::LingerBridge>(),
            session_id,
            mode,
        )
    }

    fn create_claude_session(&self, cwd: &str) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        crate::commands::open_claude_session(&store, &wait, cwd, None, None, None)
    }

    fn create_kiro_session(&self, cwd: &str, model: &str, effort: &str) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        crate::commands::open_acp_session(
            &crate::platforms::acp_cli::KIRO_SPEC,
            &store,
            &wait,
            cwd,
            None,
            Some(model),
            Some(effort),
        )
    }
    fn kiro_models(&self) -> Value {
        crate::platforms::acp_cli::compose_models(&crate::platforms::acp_cli::KIRO_SPEC, &self.0.state::<Store>())
    }
    fn create_kiro_ide_session(&self, cwd: &str) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        crate::commands::open_acp_session(&crate::platforms::acp_cli::KIRO_IDE_SPEC, &store, &wait, cwd, None, None, None)
    }

    fn create_chatgpt_session(&self, cwd: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
        use tauri::Manager;
        crate::platforms::chatgpt_desktop::create_session_with_options(&self.0.state::<Store>(), cwd, model, effort, params)
    }
    fn create_chatgpt_session_with_transport(&self, cwd: &str, model: &str, effort: &str, params: Option<&Value>, transport: Option<&str>) -> Result<Value, String> {
        use tauri::Manager;
        match crate::platforms::chatgpt_native::transport(transport)? {
            "silent" => crate::platforms::chatgpt_native::create_session(&self.0.state::<Store>(), cwd, model, effort, params),
            _ => { let mut created=self.create_chatgpt_session(cwd,model,effort,params)?;created["transport"]=json!("desktop");Ok(created) }
        }
    }

    fn warm_chatgpt_first_reply(&self, session_id: &str) {
        use tauri::Manager;
        crate::platforms::chatgpt_native::warm_first_reply(&self.0.state::<Store>(), &self.0.state::<WaitState>(), session_id);
    }

    fn chatgpt_models(&self) -> Result<Value, String> {
        crate::platforms::chatgpt_desktop::catalog_models()
    }
    fn chatgpt_models_with_transport(&self, transport: Option<&str>) -> Result<Value, String> {
        crate::platforms::chatgpt_native::compose_models_for_transport(
            &self.0.state::<Store>(), crate::platforms::chatgpt_native::transport(transport)?,
        )
    }
    fn claude_models(&self) -> Value {
        crate::platforms::acp_cli::compose_models(&crate::platforms::acp_cli::CLAUDE_SPEC, &self.0.state::<Store>())
    }

    fn chatgpt_threads(&self) -> Value {
        match crate::platforms::chatgpt_desktop::list_threads() {
            Ok(threads) => json!({
                "ok": true,
                "threads": threads
                    .into_iter()
                    .map(|thread| json!({
                        "id": thread.id,
                        "title": thread.title,
                        "cwd": thread.cwd
                    }))
                    .collect::<Vec<_>>()
            }),
            Err(error) => json!({ "ok": false, "threads": [], "error": error }),
        }
    }

    fn create_antigravity_session(&self, cwd: &str, model: Option<&str>) -> Result<Value, String> {
        use tauri::Manager;
        crate::platforms::antigravity_desktop::create_session(&self.0.state::<Store>(), cwd, model)
    }

    fn chatgpt_environment(&self) -> Result<Value, String> {
        crate::platforms::chatgpt_desktop::environment_status()
    }
    fn repair_chatgpt(&self, confirm_restart: bool) -> Result<Value, String> {
        crate::platforms::chatgpt_desktop::repair_environment(confirm_restart)
    }
    fn antigravity_environment(&self) -> Result<Value, String> {
        crate::platforms::antigravity_desktop::environment_status()
    }

    fn repair_antigravity(&self, confirm_restart: bool) -> Result<Value, String> {
        crate::commands::repair_antigravity_connection(confirm_restart)
    }

    fn antigravity_quota_refresh(&self) -> Result<Value, String> {
        crate::quota::refresh_antigravity_now();
        Ok(crate::quota::cached_json()["antigravity"].clone())
    }
    fn antigravity_models(&self) -> Value {
        crate::platforms::antigravity_desktop::model_picker_catalog(&self.0.state::<Store>())
            .unwrap_or_else(|error| json!({"ok":false,"models":[],"error":error}))
    }

    fn antigravity_summaries(&self) -> Value {
        match crate::platforms::antigravity_desktop::list_summaries() {
            Ok(summaries) => json!({
                "ok": true,
                "summaries": summaries
                    .into_iter()
                    .map(|s| json!({
                        "id": s.conversation_id,
                        "title": s.title,
                        "workspace": s.workspace,
                        "status": s.status,
                        "lastModifiedTime": s.last_modified_time,
                        "notFullyIdle": s.not_fully_idle,
                    }))
                    .collect::<Vec<_>>()
            }),
            Err(e) => json!({ "ok": false, "summaries": [], "error": e }),
        }
    }

    fn session_model(&self, session_id: &str) -> Result<Value, String> {
        use tauri::Manager;
        crate::commands::session_model_json(
            &self.0.state::<crate::store::Store>(),
            &self.0.state::<crate::autochat::LingerBridge>(),
            session_id,
        )
    }

    fn set_session_model(
        &self,
        session_id: &str,
        model: &str,
        effort: &str,
        max_mode: bool,
        model_params: Option<&Value>,
    ) -> Result<Value, String> {
        use tauri::Manager;
        crate::commands::set_session_model_json(
            &self.0.state::<crate::store::Store>(),
            &self.0.state::<crate::autochat::LingerBridge>(),
            session_id,
            model,
            effort,
            max_mode,
            model_params,
        )
    }

    fn composer_live(&self) -> Value {
        use tauri::Manager;
        self.0
            .try_state::<crate::autochat::LingerBridge>()
            .map(|bridge| bridge.composer_live())
            .unwrap_or(json!({}))
    }

    fn resolve_decision(&self, session: &str, request: &str, kind: &str, action: &str, answers: Option<&Value>) -> Result<Value, String> {
        use tauri::Manager;
        crate::commands::resolve_decision_with_actor(&self.0.state::<Store>(), &self.0.state::<crate::autochat::LingerBridge>(), session, request, kind, action, answers,true)
    }

    /// 清单之外多给 `last`：该窗口最近一个对话的模型配置（模型 + Max + 参数），手机拿它当默认值。
    /// 经已装补丁的 `composer.getStatus` 读 composer 头的 `modelConfig`；任一环拿不到就 null。
    fn models(&self, client_id: &str) -> Value {
        use tauri::Manager;
        let bridge = self.0.state::<crate::autochat::LingerBridge>();
        let workspace = bridge.client_summaries().iter()
            .find(|row| row["clientId"] == client_id)
            .and_then(|row| row["workspacePaths"][0].as_str().map(str::to_owned));
        let client_id = match crate::client_accounts::cursor::route_create(
            &self.0.state::<Store>(), &bridge, client_id.to_owned(), workspace.as_deref(),
        ) {
            Ok((target, _)) => target,
            Err(error) => return json!({"models":[],"clientId":"","reason":error,"last":null}),
        };
        // 手机点的可能是 glass 窗口里的一个项目（`<窗口>::<项目>`）：模型清单与「上一个对话」都是
        // 窗口级的东西，按窗口那半问。
        let (window_id, _) = crate::autochat::linger_bridge::split_target(&client_id);
        // 手机点了哪个窗口就只问哪个（同 compose 的规则）：`list_models_via` 对不在线的首选会退回
        // 任意窗口，那会把别的项目的清单与「上一个对话」冒充成这个窗口的。
        if !window_id.is_empty() && !bridge.connected_clients().iter().any(|c| c == window_id) {
            return json!({
                "models": [],
                "clientId": client_id,
                "reason": "选中的 Cursor 窗口 / 项目不在线了，回列表重新选一个",
                "last": null,
            });
        }
        let mut out = crate::commands::list_models_via(&bridge, window_id);
        let resolved = out
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // 清单都没拿到（补丁旧 / 窗口刚掉线），「上一个对话」也没意义，别再白等一趟 getStatus。
        let has_models = out
            .get("models")
            .and_then(Value::as_array)
            .is_some_and(|m| !m.is_empty());
        let last = (has_models && !resolved.is_empty())
            .then(|| bridge.latest_composer_of(&resolved))
            .flatten()
            .and_then(|composer_id| {
                bridge
                    .send_command(
                        &resolved,
                        "composer.getStatus",
                        json!({ "composerId": composer_id }),
                        Some(Duration::from_secs(3)),
                    )
                    .ok()
                    .and_then(|status| model_config_of(&status))
                    .map(|mut config| {
                        config["composerId"] = json!(composer_id);
                        config
                    })
            });
        out["last"] = last.unwrap_or(Value::Null);
        out
    }

    /// 与批量编排 `driver::create_composer` 同一个 `composer.create` 载荷（补丁只认这一种形状）：
    /// 带 text 且 `submit` 缺省 → 建完即提交。拿到 composerId 就在 Linger 里预建会话。
    fn compose(&self, request: &ComposeRequest) -> Result<Value, String> {
        use crate::client_accounts::cursor;
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let bridge = self.0.state::<crate::autochat::LingerBridge>();
        let connected = bridge.connected_clients();
        // 用户点了哪个窗口就只发到哪个（同批量派发的规则）：掉线就如实失败，不悄悄换窗口。
        // 目标可以是 glass 窗口里的一个项目（`<窗口>::<项目>`）：解析按窗口那半判在线、原样返回，
        // `send_command` 再把项目那半塞进 `composer.create` 的 `options.workspaceId`。
        let client_id =
            crate::autochat::orchestrator::resolve_target_client(&connected, &request.client_id)
                .ok_or_else(|| {
                    if connected.is_empty() {
                        "没有在线的 Cursor 窗口（补丁未生效，或 Cursor 没开）".to_string()
                    } else {
                        "选中的 Cursor 窗口 / 项目不在线了，回列表重新选一个".to_string()
                    }
                })?;
        let mut options = json!({
            "background": true,
            "mode": crate::autochat::normalize_composer_mode(Some(request.mode.as_str())),
            "maxMode": request.max_mode,
            "modelParams": request
                .model_params
                .iter()
                .map(|(id, value)| json!({ "id": id, "value": value }))
                .collect::<Vec<Value>>(),
        });
        if !request.model.is_empty() {
            options["model"] = json!(request.model);
        }
        // 补丁的 `composer.create` 不把 `options.images` 转成 Cursor 附件。
        // 有图时先空开对话（模式和模型仍写在 create 上），再走已经会挂图的 `composer.submit`。
        let hold_for_images = !request.images.is_empty();
        if hold_for_images {
            options["submit"] = json!(false);
        }
        let create_text = if hold_for_images {
            String::new()
        } else {
            compose_cursor_text(&request.text)
        };
        // 先从选中目标拿出路径：没装 Linger 规则就写入，失败整单停、不 create。
        // 盖章不再走 `verify_workspace_path`（它要求 `.cursor/` 或 Cursor 最近工作区，
        // glass 实体化的项目两条都不占，会把会话扔进「未归类」）。
        let selected_raw = bridge
            .client_summaries()
            .into_iter()
            .find(|c| c["clientId"].as_str() == Some(client_id.as_str()))
            .and_then(|c| c["workspacePaths"][0].as_str().map(str::to_string));
        let (client_id, account) = cursor::route_create(&store, &bridge, client_id, selected_raw.as_deref())?;
        let (created, selected, wrote) =
            compose_after_ensuring_rule(selected_raw.as_deref(), || {
                bridge.send_command(
                    &client_id,
                    "composer.create",
                    cursor::payload(json!({
                        "text": create_text,
                        "title": compose_title(&request.text),
                        "options": options,
                    }), account.as_ref()),
                    Some(Duration::from_secs(20)),
                )
            })?;
        let composer_id = created
            .get("composerId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if composer_id.is_empty() {
            return Err("Cursor 建了对话但没回 composerId，去窗口里看一眼".into());
        }
        if hold_for_images {
            let mut submit_options = json!({ "background": true });
            submit_options["images"] = json!(request.images);
            bridge
                .send_command(
                    &client_id,
                    "composer.submit",
                    cursor::payload(json!({
                        "composerId": composer_id,
                        "text": compose_cursor_text(&request.text),
                        "options": submit_options,
                    }), account.as_ref()),
                    Some(Duration::from_secs(20)),
                )
                .map_err(|e| format!("对话已建好，但图片没发出去：{e}"))?;
        }
        let workspace = compose_stamp_workspace(&composer_id, selected.as_deref());
        let wait = self.0.state::<WaitState>();
        cursor::seed(&store, account.as_ref(), &composer_id, || seed_composed_session(
            &store,
            &wait,
            &composer_id,
            &request.text,
            &request.images,
            workspace.as_deref(),
        ))?;
        crate::bridge::request_state_push();
        eprintln!(
            "[mobile] compose composer={composer_id} via {client_id} model={:?} images={} workspace={} ruleWrote={wrote}",
            request.model,
            request.images.len(),
            workspace.as_deref().unwrap_or("none"),
        );
        Ok(json!({
            "ok": true,
            "composerId": composer_id,
            "sessionId": composer_id,
            "clientId": client_id,
        }))
    }

    fn grok_bot_status(&self) -> Value {
        // Read-only. A status poll must not taskkill Grok Bot to attach CDP.
        crate::platforms::grok_bot::status_json()
    }

    fn grok_bot_agents(&self) -> Value {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let _ = crate::platforms::grok_bot::sync_account_scoped_sessions(&store);
        let (agents, source) = crate::platforms::grok_bot::resolve_agents();
        let listed = crate::platforms::grok_bot::agents_list_json(&agents, source);
        if let Err(error) =
            crate::platforms::grok_bot::ensure_missing_agent_sessions(&store, &agents)
        {
            eprintln!("[mobile] grok-bot ensure sessions: {error}");
        }
        // 与桌面 linger_list_grok_bot_agents 一致：list+ensure 后始终推状态。
        crate::bridge::request_state_push();
        listed
    }

    fn create_grok_bot_session(
        &self,
        agent_id: &str,
        agent_name: Option<&str>,
    ) -> Result<Value, String> {
        use tauri::Manager;
        let id = agent_id.trim();
        if id.is_empty() {
            return Err("请选择 Bot Agent".into());
        }
        let name = agent_name.map(str::trim).filter(|s| !s.is_empty());
        let store = self.0.state::<Store>();
        let status = crate::platforms::grok_bot::read_desktop_status();
        let linger_id = crate::platforms::grok_bot::bind_agent_session(&store, "", id, name)?;
        let _ = crate::platforms::grok_bot::focus_agent(id);
        crate::bridge::request_state_push();
        eprintln!("[mobile] grok-bot create session={linger_id} agent={id}");
        Ok(json!({
            "ok": true,
            "sessionId": linger_id,
            "engine": "grok-bot",
            "botAgentId": id,
            "botAgentName": name,
            "desktop": status.to_json(),
            "controlChannel": crate::platforms::grok_bot::CONTROL_CHANNEL,
            "note": status.note.clone(),
        }))
    }

    fn create_grok_cli_session(&self, cwd: &str, model: &str) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let wait = self.0.state::<WaitState>();
        let result = crate::commands::open_grok_cli_session(&store, &wait, cwd, model)?;
        eprintln!(
            "[mobile] grok create session={} cwd={}",
            result
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or(""),
            cwd.trim()
        );
        Ok(result)
    }

    fn create_cursor_group_session(
        &self,
        workspace: &str,
        client_id: Option<&str>,
    ) -> Result<Value, String> {
        use tauri::Manager;
        let store = self.0.state::<Store>();
        let bridge = self.0.state::<crate::autochat::LingerBridge>();
        let mut created =
            crate::commands::create_group_session(&store, &bridge, workspace, client_id)?;
        if !created.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            created["ok"] = json!(true);
        }
        eprintln!(
            "[mobile] cursor group session={} workspace={}",
            created
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or(""),
            workspace.trim()
        );
        Ok(created)
    }

    fn delete_sessions(&self, ids: &[String], state: &MobileState, skip: bool) -> Result<crate::commands::RecycledSessions, String> {
        crate::commands::recycle_sessions(&self.0.state::<Store>(), &self.0.state::<WaitState>(), Some(ids), Some(state), skip)
    }

    fn list_recycled_sessions(&self) -> Value {
        crate::session_list::trash(&self.0.state::<Store>())
    }

    fn restore_recycled_session(&self, id: &str) -> Result<bool, String> {
        crate::session_list::restore_exact(&self.0.state::<Store>(), id)
    }

    fn session_link_states(&self, ids: &BTreeSet<&str>) -> Value {
        crate::session_list::links(&self.0.state::<Store>(), ids)
    }

    fn delete_grok_bot_agent_group(&self, agent_id: &str, unbound: bool, state: &MobileState, skip: bool) -> Result<Value, String> {
        crate::platforms::grok_bot::delete_agent_group_sessions(
            &self.0.state::<Store>(), &self.0.state::<WaitState>(), agent_id, unbound, Some(state), skip,
        )
    }
}

// ---------------------------------------------------------------------------
// MobileState：开关 + token + 已连接的手机客户端
// ---------------------------------------------------------------------------

struct Client {
    generation: u64,
    view: Option<String>,
    mirrors: BTreeSet<String>,
    tx: mpsc::Sender<String>,
    /// 页面上报的 `visibilitychange`：true = 切到后台/锁屏了。手机页面看得见时不推系统
    /// 通知（页面内 toast 已经在提醒），看不见才推。新连接默认可见，页面连上后会再报一次。
    hidden: bool,
}

/// 中继出站的运行态。`generation` 每次起新 pull 线程加一；线程回写状态时带着自己的代号，
/// 旧线程晚退出不会把新配置的状态改坏。
#[derive(Default)]
struct RelayInner {
    generation: u64,
    handle: Option<relay::RelayHandle>,
    online: bool,
    last_error: Option<String>,
}

/// `mobile_sync_status` 与配对页消费的中继状态快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelaySnapshot {
    pub configured: bool,
    pub url: Option<String>,
    pub online: bool,
    pub last_error: Option<String>,
}

/// 手机在「agent 正在回复、没有等待」时发出的消息：先排着，该会话下一条等待到达时
/// 自动作为回复投出去（与手机直接回复走同一段 `resolve_and_append`）。
#[derive(Clone, Debug,PartialEq)]
struct Queued {
    owner: String,
    id: String,
    delivery_id:String,
    recycle_generation: u64,
    lifecycle_revision: u64,
    status:String,
    error:Option<String>,
    text: String,
    ts: i64,
    /// 空数组不落盘，旧队列文件没有这个字段时按没有图读。
    images: Vec<Value>,
}

/// 每个会话最多排多少条：手机上连发十几条多半是误触，再多就该等一等了。
const OUTBOX_MAX_PER_SESSION: usize = 20;

/// 队列落盘的文件名（与 sessions.json 同目录）。
const OUTBOX_FILE: &str = "mobile-outbox.json";

#[derive(Default)]
struct Inner {
    security: secure::Security,
    antigravity_repair: desktop_repair::Repairs,
    chatgpt_repair: desktop_repair::Repairs,
    relay_origin: String,
    auth_paused: bool,
    auth_epoch: u64,
    reset_pairing_generation: u64,
    auth_owner: String,
    workspace_id: String,
    account_user_id: Option<String>,
    account_managed: bool,
    account_receipts: HashMap<String, reply_receipts::Receipts>,
    enabled: bool,
    token: String,
    port: Option<u16>,
    /// 防两次 apply 抢着 bind 同一个端口。
    starting: bool,
    clients: HashMap<String, Client>,
    relay: RelayInner,
    /// 手机排下的消息，按会话分队。每次变更整份落到 `OUTBOX_FILE`，Linger 重启后原样恢复——
    /// 用户在回复中排的话，不能因为桌面重启一次就悄悄没了。
    outbox: HashMap<String, VecDeque<Queued>>,
    /// 手机正在改的那一条（session → 队列 id）。只活在内存里：改队首时先别对接进等待。
    outbox_hold: HashMap<String, String>,
    outbox_delivery_receipts:HashMap<String,HashMap<String,String>>,
    account_delivery_receipts:HashMap<String,HashMap<String,HashMap<String,String>>>,
    delivery_fingerprints:HashMap<String,HashMap<String,String>>,
    /// Complete pre-ownership queue retained when its original identity cannot
    /// be proven. It is never dispatched as the currently selected account.
    legacy_outbox: Value,
    /// Serializes concurrent wait-arrival and desktop-window flushes per session.
    outbox_sending: BTreeSet<String>,
    /// 落盘路径；None = 还没接上数据目录（测试或启动早期），只留在内存。
    persist_path: Option<std::path::PathBuf>,
    /// Web Push：VAPID 密钥对 + 手机订阅。落 `mobile-push.json`（与 outbox 同目录）。
    push: push::PushBook,
    push_path: Option<std::path::PathBuf>,
}

#[derive(Clone, Default)]
pub struct MobileState {
    auth_gate: Arc<parking_lot::ReentrantMutex<()>>,
    inner: Arc<Mutex<Inner>>,
    reply_receipts: reply_receipts::Receipts,
}

fn account_key(owner:&str)->String {owner.rsplit_once(':').map(|(key,_)|key).unwrap_or(owner).to_string()}

impl MobileState {
    pub(crate) fn account_paused(&self)->bool { self.inner.lock().expect("mobile lock").auth_paused }
    pub(crate) fn pause_account(&self) {
        crate::platforms::decision_registry::pause_account();
        let _gate = self.auth_gate.lock();
        let mut inner = self.inner.lock().expect("mobile lock");
        inner.auth_paused = true;
        inner.auth_epoch = inner.auth_epoch.saturating_add(1);
        inner.clients.clear();
        Self::stop_relay_locked(&mut inner);
        inner.relay.generation = inner.relay.generation.saturating_add(1);
    }
    pub(crate) fn install_account(&self, vault: &crate::account_vault::VaultData) -> Result<(), String> {
        let _gate = self.auth_gate.lock();
        let mut inner = self.inner.lock().map_err(|_| "mobile_lock")?;
        let owner = format!("{}:{}",vault.active_account_id.as_deref().unwrap_or("signed-out"),vault.direct_pairing.generation);
        let previous=(inner.outbox.clone(),inner.outbox_hold.clone(),inner.outbox_delivery_receipts.clone(),inner.account_delivery_receipts.clone(),inner.auth_owner.clone(),inner.legacy_outbox.clone());
        // The pristine vault is the one-time import of the unchanged single
        // identity. Stamp its legacy queue before applying cutover filtering.
        // Once any activation committed, an unowned queue cannot be assigned
        // to the new identity; set_persist_dir retains its complete raw file.
        let initial_import = !inner.account_managed && inner.auth_owner.is_empty()
            && vault.committed_operation_id.is_none() && vault.revision == 1
            && vault.direct_pairing.generation == 1
            && inner.outbox.values().flatten().all(|item| item.owner.is_empty());
        if initial_import {
            for queue in inner.outbox.values_mut() { for item in queue { item.owner = owner.clone(); } }
            inner.auth_owner = owner.clone();
            inner.legacy_outbox = Value::Null;
        }
        if inner.auth_owner != owner {
            let old_key=account_key(&inner.auth_owner);
            let mut retired=inner.outbox_delivery_receipts.clone();
            for (session,queue) in &inner.outbox { for item in queue {
                retired.entry(session.clone()).or_default().insert(item.delivery_id.clone(),if item.status=="queued"{"cancelled"}else{"unknown"}.into());
            }}
            inner.account_delivery_receipts.entry(old_key).or_default().extend(retired);
            inner.outbox_delivery_receipts=inner.account_delivery_receipts.get(&account_key(&owner)).cloned().unwrap_or_default();
            inner.outbox_hold.clear();
        }
        for queue in inner.outbox.values_mut() { queue.retain(|item| item.owner == owner); }
        inner.outbox.retain(|_,queue| !queue.is_empty());
        inner.auth_owner = owner;
        if !persist_outbox(&inner) {
            inner.outbox=previous.0;inner.outbox_hold=previous.1;inner.outbox_delivery_receipts=previous.2;inner.account_delivery_receipts=previous.3;inner.auth_owner=previous.4;inner.legacy_outbox=previous.5;
            return Err("outbox_persist_failed".into());
        }
        crate::platforms::decision_registry::bind_account(&inner.auth_owner);
        inner.auth_epoch = vault.direct_pairing.generation;
        inner.workspace_id = vault.workspace_id.clone();
        inner.account_user_id = vault.active().and_then(|a| a.user_id.clone());
        inner.account_managed = true;
        inner.auth_paused = false;
        Ok(())
    }
    fn receipts(&self) -> reply_receipts::Receipts {
        let mut inner=self.inner.lock().expect("mobile lock");
        if !inner.account_managed { return self.reply_receipts.clone(); }
        let owner=account_key(&inner.auth_owner);inner.account_receipts.entry(owner).or_default().clone()
    }
    fn can_retry_original_reply(&self, session: &str, id: &str) -> bool {
        let inner = self.inner.lock().expect("mobile lock");
        // The workspace guard pins both requests to this account and desktop.
        // Every admitted send writes its original ID to disk before dispatch.
        inner.account_managed && inner.persist_path.is_some()
            && !inner.delivery_fingerprints.get(&account_key(&inner.auth_owner))
                .is_some_and(|rows| rows.contains_key(id))
            && !inner.outbox_delivery_receipts.get(session)
                .is_some_and(|rows| rows.contains_key(id))
    }
    pub(crate) fn reset_pairing(&self) -> Option<chatgpt_reset::Pairing> {
        let inner = self.inner.lock().ok()?;
        if inner.auth_paused { return None; }
        let subject = if inner.account_managed {
            if inner.auth_owner.is_empty() || inner.auth_owner.starts_with("signed-out:") { return None; }
            account_key(&inner.auth_owner)
        } else {
            "local".into()
        };
        Some(chatgpt_reset::Pairing {
            subject, workspace: inner.workspace_id.clone(), generation: inner.auth_epoch,
            device_generation: inner.reset_pairing_generation,
        })
    }

    pub(crate) fn with_reset_pairing<T>(
        &self,
        expected: &chatgpt_reset::Pairing,
        relay_generation: Option<u64>,
        send: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = self.lock_pairing(expected, relay_generation)?;
        send()
    }

    fn lock_pairing(
        &self, expected: &chatgpt_reset::Pairing, relay_generation: Option<u64>,
    ) -> Result<AccountAuthorization<'_>, String> {
        let guard = self.auth_gate.lock();
        let current_relay = self.inner.lock().map_err(|_| "mobile_lock")?.relay.generation;
        if !self.enabled() || self.reset_pairing().as_ref() != Some(expected)
            || relay_generation.is_some_and(|generation| generation != current_relay)
        {
            return Err("手机账号或配对已变化，请重新确认".into());
        }
        Ok(guard)
    }

    fn auth_epoch(&self)->u64 { self.inner.lock().expect("mobile lock").auth_epoch }
    fn auth_live(&self,epoch:u64)->bool { let inner=self.inner.lock().expect("mobile lock");!inner.auth_paused && inner.auth_epoch==epoch }
    fn connection_metadata(&self)->Value {
        let inner=self.inner.lock().expect("mobile lock");
        json!({"ok":true,"protocolVersion":1,"workspaceId":inner.workspace_id,"userId":inner.account_user_id,"relayOrigin":if inner.relay_origin.is_empty(){relay::PUBLIC_RELAY_URL}else{inner.relay_origin.as_str()},
            "generation":inner.auth_epoch,"e2ee":{"version":1,"required":inner.security.required,"challenge":inner.security.challenge,"serverNowMs":now_ms()},"capabilities":["e2ee-envelope-v1","account-switch-v1","workspace-guard-v1","structured-decisions-v1","decision-queue-v1","decision-scoped-handles-v1","decision-reconcile-v1"]})
    }
    fn mutate_outbox_checked<T>(&self,change:impl FnOnce(&mut Inner)->Result<T,String>)->Result<T,String>{
        let mut inner=self.inner.lock().expect("mobile lock poisoned");
        let previous=(inner.outbox.clone(),inner.outbox_hold.clone(),inner.outbox_delivery_receipts.clone());
        let result=change(&mut inner);
        if result.is_ok() && inner.outbox==previous.0 && inner.outbox_hold==previous.1 && inner.outbox_delivery_receipts==previous.2{return result;}
        if result.is_err() || !persist_outbox(&inner){
            inner.outbox=previous.0;inner.outbox_hold=previous.1;inner.outbox_delivery_receipts=previous.2;
            return match result{Err(error)=>Err(error),Ok(_)=>Err("outbox_persist_failed: 队列未能持久化，本次修改未生效".into())};
        }
        result
    }
    /// 开关与 token 一次进齐。关闭即软停：所有请求 403，已连的 SSE 全断、中继停止出站
    /// （端口保持占用到进程退出，accept 循环阻塞在 `incoming()` 上，真停不值得）。
    pub fn configure(&self, enabled: bool, token: String) {
        if let Err(error)=self.configure_checked(enabled,token){eprintln!("[mobile] {error}");}
    }
    pub fn configure_checked(&self,enabled:bool,token:String)->Result<(),String>{
        let _gate = self.auth_gate.lock();
        let dropped = {
            let mut inner = self.inner.lock().expect("mobile lock poisoned");
            let pairing_changed = inner.enabled != enabled || inner.token != token;
            if enabled {
                inner.enabled=true;inner.token=token;
                if pairing_changed { inner.reset_pairing_generation = inner.reset_pairing_generation.wrapping_add(1); }
                Vec::new()
            } else {
                // 手机排的队一并清掉：用户关了手机同步，之后的等待不该再被手机上没发出去的
                // 消息静默回掉——而手机那头也已经看不到这份队列了。落盘的那份也清。
                let previous=(inner.outbox.clone(),inner.outbox_hold.clone(),inner.outbox_delivery_receipts.clone());
                let retired=inner.outbox.iter().flat_map(|(session,queue)|queue.iter().map(|item|(session.clone(),item.delivery_id.clone())).collect::<Vec<_>>()).collect::<Vec<_>>();
                for (session,delivery) in retired{inner.outbox_delivery_receipts.entry(session).or_default().insert(delivery,"cancelled".into());}
                inner.outbox.clear();
                inner.outbox_hold.clear();
                if !persist_outbox(&inner){inner.outbox=previous.0;inner.outbox_hold=previous.1;inner.outbox_delivery_receipts=previous.2;return Err("outbox_persist_failed: 队列未能持久化，本次修改未生效".into());}
                inner.enabled=false;inner.token=token;Self::stop_relay_locked(&mut inner);
                if pairing_changed { inner.reset_pairing_generation = inner.reset_pairing_generation.wrapping_add(1); }
                // 摘掉 sender，SSE 线程的 recv 拿到 Disconnected 就退出。
                inner.clients.drain().map(|(id, _)| id).collect()
            }
        };
        for id in dropped {
            eprintln!("[mobile] disabled, drop client {id}");
        }
        Ok(())
    }

    // ---- 中继 ----

    /// 让中继出站跟上期望配置：没配 → 停；配了且与在跑的不同 → 换；相同 → 不动。
    pub(crate) fn ensure_relay(&self, host: Arc<dyn MobileHost>, desired: Option<RelayConfig>) {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        let current = inner.relay.handle.as_ref().map(|h| h.config().clone());
        if current == desired {
            return;
        }
        Self::stop_relay_locked(&mut inner);
        if let Some(config) = desired {
            inner.relay.generation += 1;
            let generation = inner.relay.generation;
            inner.relay.handle = Some(relay::start(self.clone(), host, config, generation));
        }
    }

    fn stop_relay_locked(inner: &mut Inner) {
        if let Some(handle) = inner.relay.handle.take() {
            handle.stop();
        }
        inner.relay.online = false;
        inner.relay.last_error = None;
    }

    fn set_relay_status(&self, generation: u64, online: bool, last_error: Option<String>) {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if inner.relay.generation != generation {
            return;
        }
        inner.relay.online = online;
        inner.relay.last_error = last_error;
    }

    pub fn relay_snapshot(&self) -> RelaySnapshot {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        RelaySnapshot {
            configured: inner.relay.handle.is_some(),
            url: inner.relay.handle.as_ref().map(|h| h.config().url.clone()),
            online: inner.relay.online,
            last_error: inner.relay.last_error.clone(),
        }
    }

    fn relay_config(&self) -> Option<RelayConfig> {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        inner.relay.handle.as_ref().map(|h| h.config().clone())
    }

    pub fn enabled(&self) -> bool {
        self.inner.lock().expect("mobile lock poisoned").enabled
    }

    /// 空 token 视为「还没配好」，谁都不放行。
    ///
    /// 常量时间比较：`==` 在首个不等字节就短路，局域网上的计时侧信道虽然远算不上
    /// 现实威胁，但改法只有三行，没理由留着。长度不等直接拒（长度本身不是秘密）。
    pub fn token_matches(&self, presented: &str) -> bool {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        let token = inner.token.as_bytes();
        let presented = presented.as_bytes();
        if token.is_empty() || token.len() != presented.len() {
            return false;
        }
        token
            .iter()
            .zip(presented)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
    }

    pub fn token(&self) -> String {
        self.inner
            .lock()
            .expect("mobile lock poisoned")
            .token
            .clone()
    }

    pub fn port(&self) -> Option<u16> {
        self.inner.lock().expect("mobile lock poisoned").port
    }

    fn set_port(&self, port: u16) {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        inner.port = Some(port);
        inner.starting = false;
    }

    /// 想 bind 就先领号：已在跑 / 正在起 → false。失败方负责 [`Self::abort_start`]。
    fn try_claim_start(&self) -> bool {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if inner.port.is_some() || inner.starting {
            return false;
        }
        inner.starting = true;
        true
    }

    fn abort_start(&self) {
        self.inner.lock().expect("mobile lock poisoned").starting = false;
    }

    pub fn client_count(&self) -> usize {
        self.inner
            .lock()
            .expect("mobile lock poisoned")
            .clients
            .len()
    }

    /// 注册一条 SSE 连接。同名 clientId 重连（手机切后台再回来）= 新一代顶掉旧的：
    /// 旧 sender 被替换后，旧连接线程的 `recv` 拿到 `Disconnected` 就退出。
    ///
    /// 第三个返回值是**被顶掉的那一代**还订着的镜像：新连接从零开始，调用方拿它去
    /// 逐个退订（前端重连后会自己重订）。镜像运行时只认「订阅者 × 对话」这一对，
    /// 没有「按订阅者整体摘除」的接口，所以账要记在这里。
    fn register_client(
        &self,
        id: &str,
        view: Option<String>,
    ) -> (u64, mpsc::Receiver<String>, Vec<String>) {
        let (tx, rx) = mpsc::channel::<String>();
        let generation = SSE_GEN.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        // 同名重连沿用上一份可见性。iOS 锁屏后会自己把 SSE 重连上，页面还冻着，
        // 报不出 hidden。新连接若一律当成「正在看」，整段锁屏都不会推系统通知。
        // 第一次连接没有上一份，默认可见：人刚打开页面。
        let hidden = inner
            .clients
            .get(id)
            .map(|client| client.hidden)
            .unwrap_or(false);
        let stale = inner
            .clients
            .insert(
                id.to_string(),
                Client {
                    generation,
                    view,
                    mirrors: BTreeSet::new(),
                    tx,
                    hidden,
                },
            )
            .map(|old| old.mirrors.into_iter().collect())
            .unwrap_or_default();
        (generation, rx, stale)
    }

    /// 摘掉这一代客户端，返回它还订着的镜像让调用方退订。`None` = 已被新一代连接
    /// 顶掉——那种情况下客户端还在线，调用方不得再做善后。代际校验照抄
    /// linger_bridge 的 SSE 模式。
    fn unregister_client(&self, id: &str, generation: u64) -> Option<Vec<String>> {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        match inner.clients.get(id) {
            Some(client) if client.generation == generation => inner
                .clients
                .remove(id)
                .map(|client| client.mirrors.into_iter().collect()),
            _ => None,
        }
    }

    /// 切某个客户端的视角。返回它的 sender 让调用方立即推一帧，None = 没这个客户端。
    fn set_view(&self, id: &str, view: Option<String>) -> Option<mpsc::Sender<String>> {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        inner.clients.get_mut(id).map(|client| {
            client.view = view;
            client.tx.clone()
        })
    }

    /// 页面可见性。返回 false = 没这个客户端（SSE 还没连上就先报了，下次连上会再报）。
    fn set_client_hidden(&self, id: &str, hidden: bool) -> bool {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        match inner.clients.get_mut(id) {
            Some(client) => {
                client.hidden = hidden;
                true
            }
            None => false,
        }
    }

    /// 记下这台手机订了哪个对话的镜像；SSE 断线时按这份账整体退订。
    /// 返回 false = 没这台手机（没连 SSE 先来订阅，属于协议用错）。
    fn add_mirror(&self, client_id: &str, composer_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        match inner.clients.get_mut(client_id) {
            Some(client) => {
                client.mirrors.insert(composer_id.to_string());
                true
            }
            None => false,
        }
    }

    fn remove_mirror(&self, client_id: &str, composer_id: &str) {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if let Some(client) = inner.clients.get_mut(client_id) {
            client.mirrors.remove(composer_id);
        }
    }

    pub(crate) fn retire_mirror(&self, composer_id: &str, reset: &Value) {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        let frame = sse_frame("mirror", reset);
        for client in inner.clients.values_mut() {
            if client.mirrors.remove(composer_id) {
                let _ = client.tx.send(frame.clone());
            }
        }
    }

    /// 镜像帧只发给订了这个对话的手机。挂在 `TauriMirrorEmitter::emit` 上，
    /// 与桌面的 `mirror:steps` 事件同源同帧。
    pub fn broadcast_mirror(&self, snapshot: &Value) {
        let Some(composer_id) = snapshot.get("composerId").and_then(Value::as_str) else {
            return;
        };
        let inner = self.inner.lock().expect("mobile lock poisoned");
        if !inner.enabled {
            return;
        }
        let mut frame: Option<String> = None;
        for client in inner.clients.values() {
            if !client.mirrors.contains(composer_id) {
                continue;
            }
            let frame = frame.get_or_insert_with(|| sse_frame("mirror", snapshot));
            let _ = client.tx.send(frame.clone());
        }
    }

    /// 给每个已连接的手机各拼一帧（按它自己的视角）。挂在 `bridge::emit_state`
    /// 那个唯一出帧口上——ticker、bridge 断连、state_emitter 全走它，一处全覆盖。
    ///
    /// 锁内只收集目标，拼帧在锁外：拼帧要拿 `Store` 的锁，别叠着自己的。
    pub fn broadcast_state(&self, store: &Store, wait: &WaitState) {
        self.broadcast_state_with_live(store, wait, None);
    }

    pub fn broadcast_state_with_live(&self, store: &Store, wait: &WaitState, live: Option<&Value>) {
        let targets: Vec<(Option<String>, mpsc::Sender<String>)> = {
            let inner = self.inner.lock().expect("mobile lock poisoned");
            if !inner.enabled || inner.clients.is_empty() {
                return;
            }
            inner
                .clients
                .values()
                .map(|client| (client.view.clone(), client.tx.clone()))
                .collect()
        };
        for (view, tx) in targets {
            let mut payload = mobile_state_json(store, wait, view.as_deref());
            self.attach_outbox(&mut payload, view.as_deref());
            if let Some(live) = live {
                attach_composer_live(&mut payload, live);
            }
            let frame = sse_frame("state", &payload);
            // 死通道不在这清：SSE 线程发现写不动时自己 unregister。
            let _ = tx.send(frame);
        }
    }

    // ---- 发送队列（outbox） ----

    /// 接上数据目录：先把上次落盘的队列读回来，之后每次变更都写回去。
    /// 幂等——`apply_from_settings` 每次保存设置都会调，只有第一次真做事。
    pub fn set_persist_dir(&self, dir: &std::path::Path) {
        let path = dir.join(OUTBOX_FILE);
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if inner.persist_path.as_deref() == Some(path.as_path()) {
            return;
        }
        let mut restored = load_outbox(&path);
        if inner.account_managed { for queue in restored.values_mut() { queue.retain(|item|item.owner==inner.auth_owner); } restored.retain(|_,q|!q.is_empty()); }
        if let Some(doc)=std::fs::read(&path).ok().and_then(|raw|serde_json::from_slice::<Value>(&raw).ok()){
            inner.legacy_outbox = if doc.get("_owner").is_none() && !restored.is_empty() {doc.clone()} else {doc["_legacyOutbox"].clone()};
            if !inner.account_managed && inner.auth_owner.is_empty(){inner.auth_owner=doc["_owner"].as_str().unwrap_or_default().into();}
            inner.account_delivery_receipts=serde_json::from_value(doc["_accountReceipts"].clone()).unwrap_or_default();
            inner.delivery_fingerprints=serde_json::from_value(doc["_fingerprints"].clone()).unwrap_or_default();
        }
        if let Some(doc)=std::fs::read(&path).ok().and_then(|raw|serde_json::from_slice::<Value>(&raw).ok()).filter(|doc|!inner.account_managed || doc["_owner"].as_str()==Some(inner.auth_owner.as_str())){
            if let Ok(receipts)=serde_json::from_value::<HashMap<String,HashMap<String,String>>>(doc["_deliveryReceipts"].clone()){
                for (session,entries) in receipts{inner.outbox_delivery_receipts.entry(session).or_default().extend(entries);}
            }
            if let Ok(holds)=serde_json::from_value::<HashMap<String,String>>(doc["_holds"].clone()){
                for (session,id) in holds{inner.outbox_hold.entry(session).or_insert(id);}
            }
        }
        let count: usize = restored.values().map(VecDeque::len).sum();
        if count > 0 {
            eprintln!(
                "[mobile] outbox restored {count} queued message(s) from {}",
                path.display()
            );
        }
        // 只补进内存里还没有的会话：理论上此时内存是空的（启动早期），但别让磁盘覆盖掉
        // 已经排进来的新消息。
        for (session_id, queue) in restored {
            inner.outbox.entry(session_id).or_insert(queue);
        }
        inner.persist_path = Some(path);
        Self::attach_push_book(&mut inner, dir);
    }

    /// 读回推送账本；没有 VAPID 密钥就生成一对并落盘。一台桌面一对钥——换钥等于让所有
    /// 手机重新订阅，所以只在文件里根本没有时才生成。
    fn attach_push_book(inner: &mut Inner, dir: &std::path::Path) {
        let path = dir.join(push::PUSH_FILE);
        let mut book = push::PushBook::load(&path);
        let subscribed = book.subscriptions().len();
        match book.ensure_vapid(os_random) {
            Ok(true) => {
                if let Err(e) = book.save(&path) {
                    eprintln!("[push] {e}");
                }
                eprintln!("[push] generated VAPID key pair");
            }
            Ok(false) => {}
            Err(e) => eprintln!("[push] VAPID key generation failed: {e}"),
        }
        if subscribed > 0 {
            eprintln!(
                "[push] restored {subscribed} subscription(s) from {}",
                path.display()
            );
        }
        inner.push = book;
        inner.push_path = Some(path);
    }

    // ---- Web Push ----

    /// 手机订阅时要给浏览器的 `applicationServerKey`。None = 数据目录还没接上（没钥）。
    pub fn push_public_key(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("mobile lock poisoned")
            .push
            .public_key_b64()
    }

    /// 记一份订阅（`PushSubscription.toJSON()` 的形状）。返回账本里的订阅数。
    pub fn push_subscribe(&self, client: &str, body: &Value) -> Result<usize, String> {
        let mut sub = push::Subscription::from_json(client, body, now_ms())?;
        let origin = push::endpoint_origin(&sub.endpoint).unwrap_or_default();
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if inner.push.vapid().is_none() { return Err("推送密钥尚未就绪".into()); }
        if inner.account_managed {
            let expected_user=inner.account_user_id.as_deref().unwrap_or("direct");
            if sub.user_id!=expected_user || sub.workspace_id!=inner.workspace_id || sub.binding_generation.is_empty() {return Err("notification_identity_mismatch".into());}
            sub.owner=inner.auth_owner.clone();
        }
        let changed=inner.push.subscriptions().iter().find(|old|old.endpoint==sub.endpoint).is_none_or(|old|old.owner!=sub.owner || old.client!=sub.client || old.binding_generation!=sub.binding_generation || old.auth!=sub.auth || old.p256dh!=sub.p256dh || (old.muted&&!sub.muted));
        let notice_target = (changed && !sub.muted).then(|| autonomy_notice_target(&sub));
        let count = inner.push.upsert(sub);
        persist_push(&inner);
        let directory=inner.push_path.as_ref().and_then(|p|p.parent()).map(std::path::Path::to_path_buf);
        drop(inner);
        if let (Some(target), Some(directory)) = (notice_target, directory) {
            let path = directory.join("session_autonomy.db");
            if path.is_file() {
                if let Ok(mut repo) = crate::session_autonomy::Repository::open(&path) {
                    let _ = repo.wake_mobile_notices(now_ms(), &target);
                }
            }
        }
        eprintln!("[push] subscribed client={client} service={origin} total={count}");
        Ok(count)
    }

    pub fn push_unsubscribe(&self, endpoint: &str) -> bool {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        let removed = inner.push.remove(endpoint);
        if removed {
            persist_push(&inner);
        }
        removed
    }

    fn push_unsubscribe_owned(&self, client: &str, body: &Value) -> Result<bool, String> {
        let endpoint = body["endpoint"].as_str().unwrap_or_default();
        if endpoint.is_empty() { return Err("missing endpoint".into()); }
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        if inner.account_managed {
            if let Some(sub) = inner.push.subscriptions().iter().find(|sub| sub.endpoint == endpoint) {
                if sub.owner != inner.auth_owner || sub.client != client
                    || body["userId"].as_str() != Some(sub.user_id.as_str())
                    || body["workspaceId"].as_str() != Some(sub.workspace_id.as_str())
                    || body["bindingGeneration"].as_str() != Some(sub.binding_generation.as_str())
                { return Err("notification_binding_changed".into()); }
            }
        }
        let removed = inner.push.remove(endpoint);
        if removed { persist_push(&inner); }
        Ok(removed)
    }

    /// 这台手机（client）有没有订阅。
    #[cfg(test)]
    pub fn push_subscribed(&self, client: &str) -> bool {
        !self
            .inner
            .lock()
            .expect("mobile lock poisoned")
            .push
            .for_client(client)
            .is_empty()
    }

    /// 手机切了免打扰：这台手机（client）的订阅全部置位并落盘。返回实际改动的订阅数——
    /// 没订阅的手机是 0，页面内的静音仍由手机自己管，这里只负责推送的门。
    pub fn push_set_muted(&self, client: &str, muted: bool) -> usize {
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        let changed = inner.push.set_muted(client, muted);
        if changed > 0 {
            persist_push(&inner);
        }
        eprintln!("[push] client={client} muted={muted} ({changed} subscription(s) changed)");
        changed
    }

    /// 「回来了」该推给谁。iPhone 锁屏后页面连接常常还在，而且仍报自己可见，
    /// 按「正在看」跳过的话，整段锁屏都没有系统通知。连接还在也推。
    /// 开了免打扰的手机不推：免打扰的门只能开在这里——SW 收到推送就必须弹
    ///（见 `web/sw.js` 头部），到了手机再静音走不通。
    fn push_targets_for_turn(inner: &Inner) -> Vec<push::Subscription> {
        inner
            .push
            .subscriptions()
            .iter()
            .filter(|sub| !sub.muted && (!inner.account_managed || sub.owner==inner.auth_owner))
            .cloned()
            .collect()
    }

    /// 一条等待刚到（`bridge::handle_frame` 的 waitRequest 分支，与桌面系统通知同一处）。
    /// 投递在后台线程里做：加密 + 出网几百毫秒，不能占着 bridge 线程。
    pub fn push_turn(&self, notice: &Value) {
        let session_id = notice
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let (targets, skipped) = {
            let inner = self.inner.lock().expect("mobile lock poisoned");
            if !inner.enabled || inner.auth_paused { return; }
            let targets = Self::push_targets_for_turn(&inner);
            (targets, inner.push.subscriptions().len())
        };
        let skipped = skipped - targets.len();
        if targets.is_empty() {
            if skipped > 0 {
                eprintln!("[push] turn sid={session_id} skipped={skipped} (muted)");
            }
            return;
        }
        let payload = push_payload_for_turn(notice);
        let topic = (!session_id.is_empty()).then(|| push::topic_for(session_id));
        let state = self.clone();
        let label = format!("turn sid={session_id} skipped={skipped}");
        let spawned = thread::Builder::new()
            .name("mobile-push".into())
            .spawn(move || {
                state.push_deliver_now(
                    &payload,
                    topic.as_deref(),
                    &targets,
                    &push::ReqwestTransport,
                    &label,
                );
            });
        if let Err(e) = spawned {
            eprintln!("[push] cannot spawn delivery thread: {e}");
        }
    }

    /// Each current, unmuted subscription has a binding key for receipts and a
    /// stable recipient key for deduplication when that phone re-subscribes.
    pub(crate) fn autonomy_push_targets(&self) -> Vec<(MobileNoticeTarget, push::Subscription)> {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        if !inner.enabled || inner.auth_paused {
            return vec![];
        }
        Self::push_targets_for_turn(&inner)
            .into_iter()
            .map(|sub| (autonomy_notice_target(&sub), sub))
            .collect()
    }
    pub(crate) fn deliver_autonomy_notice(
        &self,
        notice: &Value,
        binding_key: &str,
        target: &push::Subscription,
    ) -> push::DeliveryReport {
        let mut body: Value = serde_json::from_slice(&push_payload_for_turn(notice))
            .unwrap_or_else(|_| json!({}));
        body["noticeId"] = notice["noticeId"].clone();
        body["targetKey"] = json!(binding_key);
        self.push_deliver_now(
            &serde_json::to_vec(&body).unwrap_or_default(),
            None,
            std::slice::from_ref(target),
            &push::ReqwestTransport,
            "autonomy durable notice",
        )
    }

    /// 「5 秒后推一条测试」：只推给这台手机，忽略前台抑制——用户就是要在锁屏上看到它。
    /// 没有该手机的订阅回 Err（路由据此给 404）。
    pub fn push_test(&self, client: &str, delay: Duration) -> Result<(), String> {
        let targets = {
            let inner = self.inner.lock().expect("mobile lock poisoned");
            inner.push.for_client(client)
        };
        if targets.is_empty() {
            return Err("这台手机还没有订阅".into());
        }
        let payload = serde_json::to_vec(&json!({
            "title": "Linger",
            "body": "测试通知：锁屏提醒已就绪",
            "tag": "linger-test",
        }))
        .unwrap_or_default();
        let state = self.clone();
        let label = format!("test client={client}");
        let spawned = thread::Builder::new()
            .name("mobile-push-test".into())
            .spawn(move || {
                thread::sleep(delay);
                state.push_deliver_now(&payload, None, &targets, &push::ReqwestTransport, &label);
            });
        spawned
            .map(|_| ())
            .map_err(|e| format!("cannot spawn delivery thread: {e}"))
    }

    /// 同步投递并按结果修账本（失效的订阅删掉、落盘）。测试直接调它，生产由上面两个方法
    /// 在后台线程里调。
    pub(crate) fn push_deliver_now(
        &self,
        payload: &[u8],
        topic: Option<&str>,
        targets: &[push::Subscription],
        transport: &dyn push::PushTransport,
        label: &str,
    ) -> push::DeliveryReport {
        let Some(keys) = self
            .inner
            .lock()
            .expect("mobile lock poisoned")
            .push
            .vapid()
            .cloned()
        else {
            eprintln!("[push] {label}: no VAPID key, nothing sent");
            return push::DeliveryReport::default();
        };
        // VAPID sub 用中继 origin：Apple 对 `mailto:…@localhost` 回 403 BadJwtToken（真机验过）。
        let relay_url = self.relay_config().map(|config| config.url);
        let subject = push::vapid_subject_for(relay_url.as_deref());
        let sender = push::Sender {
            keys: &keys,
            subject: &subject,
            random: os_random,
            now_secs: now_ms() / 1000,
        };
        let managed=self.inner.lock().expect("mobile lock").account_managed;
        let report = if !managed { sender.deliver(targets,payload,topic,transport) } else {
            let mut report=push::DeliveryReport::default();
            for target in targets {
                let _gate=self.auth_gate.lock();
                {
                    let inner=self.inner.lock().expect("mobile lock");
                    if inner.auth_paused || !inner.enabled || target.owner!=inner.auth_owner || !inner.push.subscriptions().contains(target) {continue;}
                }
                let mut document:Value=serde_json::from_slice(payload).unwrap_or_else(|_|json!({}));
                document["userId"]=json!(target.user_id);document["workspaceId"]=json!(target.workspace_id);document["bindingGeneration"]=json!(target.binding_generation);
                document["notificationId"]=json!(document["noticeId"].as_str().filter(|id|id.starts_with("notice/")).map(str::to_owned).unwrap_or_else(||generate_token().unwrap_or_else(|_|crate::store::gen_id("notice"))));
                let session=document["sessionId"].as_str().unwrap_or_default().to_string();
                document["tag"]=json!(format!("linger:{}:{}:{session}",target.user_id,target.workspace_id));
                let body=serde_json::to_vec(&document).unwrap_or_default();
                let scoped_topic=push::topic_for(&format!("{}:{}:{session}",target.user_id,target.workspace_id));
                let one=sender.deliver(std::slice::from_ref(target),&body,Some(&scoped_topic),transport);
                report.sent+=one.sent;report.failed+=one.failed;report.pruned.extend(one.pruned);
            }
            report
        };
        if !report.pruned.is_empty() {
            let mut inner = self.inner.lock().expect("mobile lock poisoned");
            for endpoint in &report.pruned {
                inner.push.remove(endpoint);
            }
            persist_push(&inner);
        }
        eprintln!(
            "[push] {label} sent={} failed={} pruned={}",
            report.sent,
            report.failed,
            report.pruned.len()
        );
        report
    }

    /// 排一条纯文本。返回排在第几位（1 起）；满了给 Err。
    pub fn enqueue_outbox(&self, session_id: &str, text: &str) -> Result<(String, usize), String> {
        self.enqueue_outbox_with(session_id, text, &[])
    }

    /// 排一条，图片跟文案一起留着。回复中再发的图不能在入队时丢掉。
    pub fn enqueue_outbox_with(
        &self,
        session_id: &str,
        text: &str,
        images: &[Value],
    ) -> Result<(String, usize), String> {
        self.enqueue_outbox_with_delivery(session_id,text,images,None)
            .map(|(id, position, _)| (id, position))
    }

    fn enqueue_outbox_with_delivery(&self,session_id:&str,text:&str,images:&[Value],delivery_id:Option<&str>)->Result<(String,usize,i64),String>{
        self.enqueue_outbox_at_generation(session_id, text, images, delivery_id, 0)
    }

    fn enqueue_outbox_at_generation(&self,session_id:&str,text:&str,images:&[Value],delivery_id:Option<&str>,recycle_generation:u64)->Result<(String,usize,i64),String>{
        self.enqueue_outbox_at_revision(session_id, text, images, delivery_id, recycle_generation, 0)
    }

    fn enqueue_outbox_at_revision(&self,session_id:&str,text:&str,images:&[Value],delivery_id:Option<&str>,recycle_generation:u64,lifecycle_revision:u64)->Result<(String,usize,i64),String>{
        self.mutate_outbox_checked(|inner|{
        let owner = inner.auth_owner.clone();
        let queue = inner.outbox.entry(session_id.to_string()).or_default();
        if let Some((position,item))=delivery_id.and_then(|id|queue.iter().enumerate().find(|(_,item)|item.id==id)){
            if item.text!=text || item.images!=images{return Err("投递标识已用于另一条排队消息".into());}
            return Ok((item.id.clone(),position+1,item.ts));
        }
        if queue.len() >= OUTBOX_MAX_PER_SESSION {
            return Err(format!(
                "这个会话已排了 {OUTBOX_MAX_PER_SESSION} 条，先等 agent 回来"
            ));
        }
        let id = delivery_id.map(str::to_owned).unwrap_or_else(||crate::store::gen_id("q"));
        let ts = now_ms();
        queue.push_back(Queued {
            owner,
            id: id.clone(),
            delivery_id:id.clone(),status:"queued".into(),error:None,
            recycle_generation,
            lifecycle_revision,
            text: text.to_string(),
            ts,
            images: images.to_vec(),
        });
        let position = queue.len();
        Ok((id, position, ts))
        })
    }

    /// 撤回一条。返回是否真有这条。
    fn outbox_item_is_sending(inner: &Inner, session_id: &str, id: &str) -> bool {
        inner.outbox_sending.contains(session_id)
            && inner.outbox.get(session_id).and_then(|queue| queue.front())
                .is_some_and(|head| head.id == id)
    }

    pub fn remove_outbox(&self, session_id: &str, id: &str) -> bool {
        self.remove_outbox_checked(session_id,id).unwrap_or_else(|error|{eprintln!("[mobile] {error}");false})
    }
    pub fn remove_outbox_checked(&self,session_id:&str,id:&str)->Result<bool,String>{
        self.mutate_outbox_checked(|inner|{
        if Self::outbox_item_is_sending(inner, session_id, id) { return Ok(false); }
        let Some(queue) = inner.outbox.get_mut(session_id) else {
            return Ok(false);
        };
        let deliveries=queue.iter().filter(|item|item.id==id).map(|item|item.delivery_id.clone()).collect::<Vec<_>>();
        let before = queue.len();
        queue.retain(|item| item.id != id);
        let removed = queue.len() != before;
        if queue.is_empty() {
            inner.outbox.remove(session_id);
        }
        if removed {
            for delivery in deliveries{inner.outbox_delivery_receipts.entry(session_id.into()).or_default().insert(delivery,"cancelled".into());}
            if inner.outbox_hold.get(session_id).map(String::as_str) == Some(id) {
                inner.outbox_hold.remove(session_id);
            }
        }
        Ok(removed)
        })
    }

    /// 手机开始改这一条。队首被按住时，等待到达也不对接，免得发出去的还是旧文。
    pub fn hold_outbox(&self, session_id: &str, id: &str) -> bool {
        self.hold_outbox_checked(session_id,id).unwrap_or_else(|error|{eprintln!("[mobile] {error}");false})
    }
    pub fn hold_outbox_checked(&self,session_id:&str,id:&str)->Result<bool,String>{
        self.mutate_outbox_checked(|inner|{
        if Self::outbox_item_is_sending(inner, session_id, id) { return Ok(false); }
        if inner.outbox.get(session_id).and_then(|queue|queue.iter().find(|item|item.id==id)).is_some_and(|item|item.status!="queued"){
            return Err("delivery_unknown: 这条消息受理状态待核对，不能编辑或暂停原投递".into());
        }
        let exists = inner
            .outbox
            .get(session_id)
            .is_some_and(|queue| queue.iter().any(|item| item.id == id && item.status=="queued"));
        if !exists {
            return Ok(false);
        }
        inner
            .outbox_hold
            .insert(session_id.to_string(), id.to_string());
        Ok(true)
        })
    }

    /// 取消修改。只有按住的就是这一条才松开。
    pub fn release_outbox(&self, session_id: &str, id: &str) {
        if let Err(error)=self.release_outbox_checked(session_id,id){eprintln!("[mobile] {error}");}
    }
    pub fn release_outbox_checked(&self,session_id:&str,id:&str)->Result<(),String>{
        self.mutate_outbox_checked(|inner|{
        if inner.outbox_hold.get(session_id).map(String::as_str) == Some(id) {
            inner.outbox_hold.remove(session_id);
        }
        Ok(())
        })
    }

    /// 改排队文案。纯文本改成空的拒绝；还挂着图片时可以只留图。没有这条：空文案仍拒绝，其它 Ok(false)。
    pub fn update_outbox(&self, session_id: &str, id: &str, text: &str) -> Result<bool, String> {
        let text = text.trim();
        self.mutate_outbox_checked(|inner|{
        if Self::outbox_item_is_sending(inner, session_id, id) {
            return Err("这条消息正在发送，请稍后再试".into());
        }
        let Some(queue) = inner.outbox.get_mut(session_id) else {
            if text.is_empty() {
                return Err("不能改成空的".to_string());
            }
            return Ok(false);
        };
        let Some(item) = queue.iter_mut().find(|item| item.id == id) else {
            if text.is_empty() {
                return Err("不能改成空的".to_string());
            }
            return Ok(false);
        };
        if item.status!="queued"{return Err("delivery_unknown: 这条消息受理状态待核对，只能核对原投递或移除，不能编辑".into());}
        if text.is_empty() && item.images.is_empty() {
            return Err("不能改成空的".to_string());
        }
        let previous_delivery=item.delivery_id.clone();
        item.text = text.to_string();item.delivery_id=crate::store::gen_id("phone-edited-");item.error=None;
        inner.outbox_delivery_receipts.entry(session_id.into()).or_default().insert(previous_delivery,"superseded".into());
        if inner.outbox_hold.get(session_id).map(String::as_str) == Some(id) {
            inner.outbox_hold.remove(session_id);
        }
        Ok(true)
        })
    }

    /// 会话删了，它名下排着的消息一起清：不清的话 agent 之后在同一个 id 上再来等待
    /// （新会话同 id），排着的旧话会被自动投进去。返回是否真清掉了什么。
    pub fn drop_outbox(&self, session_ids: &[String]) -> bool {
        self.drop_outbox_checked(session_ids).unwrap_or_else(|error|{eprintln!("[mobile] {error}");false})
    }
    pub fn drop_outbox_checked(&self,session_ids:&[String])->Result<bool,String>{
        self.mutate_outbox_checked(|inner|{
        let mut changed = false;
        for id in session_ids {
            if let Some(queue)=inner.outbox.remove(id){
                for item in queue{inner.outbox_delivery_receipts.entry(id.clone()).or_default().insert(item.delivery_id,"cancelled".into());}
                inner.outbox_hold.remove(id);changed=true;
            }
        }
        Ok(changed)
        })
    }

    fn prune_recycled_outbox(&self, session: &str, generation: u64) -> Result<(), String> {
        if generation == 0 { return Ok(()); }
        self.mutate_outbox_checked(|inner| {
            let Some(queue) = inner.outbox.get_mut(session) else { return Ok(()) };
            let retired: Vec<_> = queue.iter().filter(|item| item.recycle_generation != generation)
                .map(|item| (item.id.clone(), item.delivery_id.clone())).collect();
            if retired.is_empty() { return Ok(()); }
            queue.retain(|item| item.recycle_generation == generation);
            if queue.is_empty() { inner.outbox.remove(session); }
            for (id, delivery) in retired {
                if inner.outbox_hold.get(session) == Some(&id) { inner.outbox_hold.remove(session); }
                inner.outbox_delivery_receipts.entry(session.to_owned()).or_default()
                    .insert(delivery, "cancelled".into());
            }
            Ok(())
        })
    }

    pub fn outbox_len(&self, session_id: &str) -> usize {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        inner.outbox.get(session_id).map_or(0, VecDeque::len)
    }
    /// Explicitly confirmed unsent recovery. Never mutate an active send or a
    /// newer incarnation of the same queue row, and commit before any wakeup.
    fn retry_unknown_outbox_checked(&self, session:&str, id:&str, expected:&str, lifecycle_revision:u64)->Result<String,String>{
        self.mutate_outbox_checked(|inner|{
            if !inner.enabled || inner.auth_paused{return Err("手机连接暂不可用".into());}
            if Self::outbox_item_is_sending(inner,session,id){return Err("这条消息正在投递，请稍后核对".into());}
            let owner=inner.auth_owner.clone();let managed=inner.account_managed;
            let item=inner.outbox.get_mut(session).and_then(|q|q.front_mut()).ok_or("原队首已变化，请刷新后重试")?;
            if item.id!=id || item.delivery_id!=expected || item.status!="unknown" || managed && item.owner!=owner{
                return Err("原投递已变化，请重新核对队首消息".into());
            }
            item.lifecycle_revision = lifecycle_revision;
            let replacement=crate::store::gen_id("phone-retry-");
            item.delivery_id=replacement.clone();item.status="queued".into();item.error=None;
            inner.outbox_hold.remove(session);
            let receipts=inner.outbox_delivery_receipts.entry(session.into()).or_default();
            receipts.insert(expected.into(),"superseded".into());receipts.insert(replacement.clone(),"queued".into());
            Ok(replacement)
        })
    }
    fn outbox_delivery(&self,session:&str,id:&str)->Option<Queued>{
        self.inner.lock().expect("mobile lock poisoned").outbox.get(session)?.iter().find(|item|item.id==id || item.delivery_id==id).cloned()
    }

    fn resume_lifecycle_outbox(&self, session: &str, snapshot: &Queued, revision: u64) -> Result<(), String> {
        self.mutate_outbox_checked(|inner| {
            if Self::outbox_item_is_sending(inner, session, &snapshot.id) {
                return Err("这条消息正在投递".into());
            }
            let item = inner.outbox.get_mut(session).and_then(|queue| queue.front_mut())
                .filter(|row| *row == snapshot && row.status == "queued")
                .ok_or("待发内容已变化，请先处理队首")?;
            item.lifecycle_revision = revision;
            item.error = None;
            Ok(())
        })
    }
    fn outbox_delivery_status(&self, session: &str, id: &str) -> Option<Value> {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        let (index, item) = inner.outbox.get(session)?.iter().enumerate()
            .find(|(_, item)| item.id == id || item.delivery_id == id)?;
        let unknown = item.status != "queued";
        Some(json!({"ok":true,"queued":!unknown,"pending":unknown,"deliveryUnknown":unknown,
            "requestId":item.delivery_id,"id":item.id,"position":index+1,"outboxTs":now_ms(),"error":item.error}))
    }
    fn reserve_delivery(&self,session:&str,id:&str,body:&Value)->Result<Option<String>,String>{
        use sha2::{Digest,Sha256};
        let fingerprint=format!("{:x}",Sha256::digest(serde_json::to_vec(body).map_err(|_|"reply_encode")?));
        let mut inner=self.inner.lock().map_err(|_|"mobile_lock")?;
        let key=account_key(&inner.auth_owner);
        let hashes=inner.delivery_fingerprints.entry(key.clone()).or_default();
        if hashes.get(id).is_some_and(|old|old!=&fingerprint){return Err("requestId already used for another message".into());}
        if let Some(status)=inner.outbox_delivery_receipts.get(session).and_then(|rows|rows.get(id)){return Ok(Some(status.clone()));}
        inner.delivery_fingerprints.entry(key.clone()).or_default().insert(id.into(),fingerprint);
        inner.outbox_delivery_receipts.entry(session.into()).or_default().insert(id.into(),"reserved".into());
        if !persist_outbox(&inner){
            inner.outbox_delivery_receipts.get_mut(session).map(|rows|rows.remove(id));
            inner.delivery_fingerprints.get_mut(&key).map(|rows|rows.remove(id));
            return Err("outbox_persist_failed: 提交记录未保存，未执行发送".into());
        }
        Ok(None)
    }
    fn record_delivery_result(&self,session:&str,id:&str,response:&Dispatch)->bool {
        let Dispatch::Response(response)=response else{return false;};
        let value:Value=serde_json::from_slice(&response.body).unwrap_or_else(|_|json!({}));
        let status=if value["accepted"]==true || value["ok"]==true && value["queued"]!=true && value["pending"]!=true && value["deliveryUnknown"]!=true {"accepted"}
            else if value["queued"]==true {"queued"}else if value["deliveryCancelled"]==true {"cancelled"}
            else if value["deliveryUnknown"]==true || value["pending"]==true {"unknown"}else{"rejected"};
        let mut inner=self.inner.lock().expect("mobile lock");
        inner.outbox_delivery_receipts.entry(session.into()).or_default().insert(id.into(),status.into());
        persist_outbox(&inner)
    }
    fn retired_delivery(&self,session:&str,delivery:&str)->Option<String>{
        self.inner.lock().expect("mobile lock poisoned").outbox_delivery_receipts.get(session)?.get(delivery).cloned()
    }
    fn observe_delivery_status(&self,session:&str,delivery:&str,value:&Value)->bool{
        let accepted=value["accepted"]==true && value["ok"]==true;
        let cancelled=value["deliveryCancelled"]==true;
        if accepted{self.receipts().confirm(delivery,session);}
        let mut inner=self.inner.lock().expect("mobile lock poisoned");let mut changed=false;let mut removed_ids=Vec::new();
        if let Some(queue)=inner.outbox.get_mut(session){
            if accepted || cancelled {
                removed_ids=queue.iter().filter(|item|item.delivery_id==delivery).map(|item|item.id.clone()).collect();
                queue.retain(|item|item.delivery_id!=delivery);changed=!removed_ids.is_empty();
            }else if value["deliveryUnknown"]==true{
                for item in queue.iter_mut().filter(|item|item.delivery_id==delivery){
                    let error=value["error"].as_str().map(str::to_owned);
                    changed|=item.status!="unknown"||item.error!=error;item.status="unknown".into();item.error=error;
                }
            }
        }
        if cancelled || accepted && changed {
            let next_status = if cancelled { "cancelled" } else { "accepted" };
            let previous = inner.outbox_delivery_receipts.entry(session.into()).or_default()
                .insert(delivery.into(), next_status.into());
            changed |= previous.as_deref() != Some(next_status);
            if inner.outbox_hold.get(session).is_some_and(|id|removed_ids.contains(id)){inner.outbox_hold.remove(session);}
            if inner.outbox.get(session).is_some_and(VecDeque::is_empty){inner.outbox.remove(session);}
        }
        if changed{persist_outbox(&inner);}drop(inner);
        if changed{crate::bridge::request_state_push();}
        if accepted && changed{crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();}
        accepted
    }

    /// ChatGPT shares one desktop window: also wake offline conversations that
    /// queued while a different conversation owned it. Keep oldest heads first.
    pub(crate) fn flush_chatgpt_outboxes(&self, store: &Store, host: &dyn MobileHost) -> bool {
        let mut pending = {
            let inner = self.inner.lock().expect("mobile lock poisoned");
            inner.outbox.iter().filter_map(|(id, queue)| {
                queue.front().map(|head| (head.ts, id.clone()))
            }).collect::<Vec<_>>()
        };
        pending.sort();
        let mut delivered = false;
        for (_, id) in pending {
            if crate::commands::session_is_chatgpt(store, &id) {
                delivered |= self.flush_outbox(&id, host);
            }
        }
        delivered
    }

    pub(crate) fn has_outbox(&self) -> bool {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        inner.outbox.values().any(|queue| !queue.is_empty())
    }

    pub(crate) fn has_outbox_for_session(&self, session: &str) -> bool {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        inner
            .outbox
            .get(session)
            .is_some_and(|queue| !queue.is_empty())
    }

    pub(crate) fn outbox_session_ids(&self) -> BTreeSet<String> {
        self.inner.lock().expect("mobile lock poisoned").outbox.iter()
            .filter(|(_, queue)| !queue.is_empty()).map(|(id, _)| id.clone()).collect()
    }

    /// 该会话新到一条等待：把队首那条作为回复投出去。
    ///
    /// 只投一条——一条等待只能回一次，其余继续排着等下一条等待。`host.reply` 拿到
    /// `false`（桌面那边抢先回了这条等待）或出错时把消息放回队首，不丢。返回是否投出。
    pub fn flush_outbox(&self, session_id: &str, host: &dyn MobileHost) -> bool {
        let _gate=self.auth_gate.lock();
        if host.guard_visible_session(session_id).is_err() { return false; }
        let generation = host.recycle_generation(session_id);
        let lifecycle = host.chatgpt_lifecycle_revision(session_id);
        if self.prune_recycled_outbox(session_id, generation).is_err() { return false; }
        let next = {
            let mut inner = self.inner.lock().expect("mobile lock poisoned");
            // Boot may retain a durable queue after a failed disable write.
            // Every dispatcher, including bridge wait wakeups, must stay off.
            if !inner.enabled || inner.auth_paused {
                return false;
            }
            if inner.outbox_sending.contains(session_id) {
                return false;
            }
            let held = inner.outbox_hold.get(session_id).cloned();
            let owner=inner.auth_owner.clone();let managed=inner.account_managed;
            let queue = inner.outbox.get_mut(session_id);
            if queue.as_ref().and_then(|q| q.front()).is_some_and(|head|
                head.status == "queued" && head.lifecycle_revision != lifecycle) {
                return false;
            }
            if queue
                .as_ref()
                .and_then(|q| q.front())
                .is_some_and(|head| held.as_deref() == Some(head.id.as_str()))
            {
                return false;
            }
            // Retain the head until delivery is acknowledged. Another enqueue
            // can persist the queue while the host is submitting this message.
            let next = queue.and_then(|queue|queue.front_mut().filter(|head|!managed||head.owner==owner).map(|head|{
                let next=head.clone();
                // A crash after the write but before its ACK must reboot into
                // reconciliation, never into an ordinary editable queued item.
                if head.status=="queued"{head.status="sending".into();}
                next
            }));
            if next.is_some() {
                inner.outbox_sending.insert(session_id.to_owned());
                if !persist_outbox(&inner){
                    inner.outbox_sending.remove(session_id);
                    if let Some(head)=inner.outbox.get_mut(session_id).and_then(|q|q.front_mut()){
                        if head.status=="sending"{head.status="queued".into();head.error=Some("队列未能持久化，本次未发送".into());}
                    }
                    return false;
                }
            }
            next
        };
        let Some(item) = next else { return false; };
        { let inner=self.inner.lock().expect("mobile lock");
          if inner.account_managed && item.owner!=inner.auth_owner { return false; }
        }
        let known=host.reply_delivery_status(session_id,&item.delivery_id);
        if let Some(value) = known.as_ref().filter(|value| value["deliveryCancelled"] == true) {
            self.observe_delivery_status(session_id, &item.delivery_id, value);
            self.inner.lock().expect("mobile lock poisoned").outbox_sending.remove(session_id);
            return false;
        }
        let (delivered,unknown,error)=if let Some(value)=known.filter(|v|v["accepted"]==true || v["deliveryUnknown"]==true){
            (value["ok"]==true && value["accepted"]==true,value["deliveryUnknown"]==true,value["error"].as_str().map(str::to_owned))
        }else if item.status!="queued"{
            // Unknown/sending heads may only query their original delivery ID.
            (false,true,item.error.clone())
        }else{
            match host.guard_chatgpt_lifecycle(session_id, item.lifecycle_revision)
                .and_then(|()| host.reply_at_revision(session_id,&item.text,&item.images,&item.delivery_id,
                    item.recycle_generation,item.lifecycle_revision)) {
                Ok(value) if value["deliveryCancelled"] == true => {
                    self.observe_delivery_status(session_id, &item.delivery_id, &value);
                    self.inner.lock().expect("mobile lock poisoned").outbox_sending.remove(session_id);
                    return false;
                }
                Ok(value)=>(value.as_bool().unwrap_or(false),false,None),
                Err(error)=>{eprintln!("[mobile] outbox flush failed session={session_id}: {error}");(false,unknown_delivery_error(&error),Some(error))}
            }
        };
        let mut inner = self.inner.lock().expect("mobile lock poisoned");
        inner.outbox_sending.remove(session_id);
        if delivered {
            eprintln!(
                "[mobile] outbox delivered session={session_id} id={}",
                item.id
            );
            if let Some(queue) = inner.outbox.get_mut(session_id) {
                queue.retain(|queued| !(queued.id==item.id && queued.delivery_id==item.delivery_id));
            }
            if inner.outbox.get(session_id).is_some_and(VecDeque::is_empty) {
                inner.outbox.remove(session_id);
            }
            inner.outbox_delivery_receipts.entry(session_id.into()).or_default().insert(item.delivery_id.clone(),"accepted".into());
            if inner.outbox_hold.get(session_id)==Some(&item.id){inner.outbox_hold.remove(session_id);}
        }else if let Some(head)=inner.outbox.get_mut(session_id).and_then(|queue|queue.iter_mut().find(|head|head.id==item.id && head.delivery_id==item.delivery_id)){
            head.status=if unknown{"unknown"}else{"queued"}.into();head.error=error;
        }
        persist_outbox(&inner);drop(inner);crate::bridge::request_state_push();
        if delivered{self.receipts().confirm(&item.delivery_id,session_id);crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();}
        delivered
    }

    /// 帧里附上队列：正在看的会话给全文（手机要画「排队中」列表并支持撤回），
    /// 其余只给条数（列表徽标够用，也别把别的会话的草稿全量广播）。
    fn decorate_frame(&self, host: &dyn MobileHost, frame: &mut Value, view: Option<&str>) {
        self.attach_outbox(frame, view);
        attach_composer_live(frame, &host.composer_live());
    }

    pub fn attach_outbox(&self, frame: &mut Value, view: Option<&str>) {
        let inner = self.inner.lock().expect("mobile lock poisoned");
        let visible = frame["sessions"].as_array().map(|rows| rows.iter()
            .filter_map(|row| row["id"].as_str()).collect::<BTreeSet<_>>());
        let scoped_view = view.filter(|id| visible.as_ref().is_none_or(|rows| rows.contains(id)));
        let mut counts = serde_json::Map::new();
        let mut items = Vec::new();
        for (session_id, queue) in inner.outbox.iter() {
            if visible.as_ref().is_some_and(|rows| !rows.contains(session_id.as_str())) { continue; }
            let generation = frame["sessionRecycleVersions"][session_id].as_u64().unwrap_or(0);
            let lifecycle = frame["sessions"].as_array().into_iter().flatten().find(|row| row["id"] == *session_id)
                .map(|row| &row[crate::platforms::chatgpt_lifecycle::FIELD]).unwrap_or(&Value::Null);
            let current = || queue.iter().filter(|item| item.recycle_generation == generation);
            let count = current().count();
            if count == 0 { continue; }
            counts.insert(session_id.clone(), json!(count));
            if scoped_view == Some(session_id.as_str()) {
                items = current()
                    .map(|item| {
                        json!({
                            "id": item.id,
                            "deliveryId":item.delivery_id,"requestId":item.delivery_id,"status":item.status,
                            "deliveryUnknown":item.status=="unknown","error":item.error,
                            "editable":item.status=="queued" && !inner.outbox_sending.contains(session_id),
                            "lifecycleHeld":item.status=="queued" && item.lifecycle_revision != lifecycle["revision"].as_u64().unwrap_or(0),
                            "text": item.text,
                            "ts": item.ts,
                            "imageCount": item.images.len(),
                        })
                    })
                    .collect();
            }
        }
        if let Some(obj) = frame.as_object_mut() {
            obj.insert("outboxCounts".into(), Value::Object(counts));
            obj.insert("outboxSessionId".into(), json!(scoped_view));
            obj.insert("outboxTs".into(), json!(now_ms()));
            obj.insert("outbox".into(), Value::Array(items));
        }
    }
}

/// 传递可见会话的模式、运行状态和决策；完整模型配置仍留在桌面。
fn attach_composer_live(frame: &mut Value, live: &Value) {
    let slim = slim_composer_live_for_frame(frame, live);
    crate::platforms::decisions::decorate_status(frame, live);
    if let Some(obj) = frame.as_object_mut() {
        obj.insert("composerLive".into(), slim);
    }
}

fn slim_composer_live_for_frame(frame: &Value, live: &Value) -> Value {
    let Some(live_map) = live.as_object() else {
        return json!({});
    };
    let mut ids = Vec::new();
    if let Some(sessions) = frame.get("sessions").and_then(Value::as_array) {
        for session in sessions {
            if let Some(id) = session.get("id").and_then(Value::as_str) {
                ids.push(id.to_string());
            }
        }
    }
    if let Some(id) = frame.get("viewSessionId").and_then(Value::as_str) {
        ids.push(id.to_string());
    }
    if let Some(id) = frame
        .get("activeSession")
        .and_then(|session| session.get("id"))
        .and_then(Value::as_str)
    {
        ids.push(id.to_string());
    }
    let mut out = serde_json::Map::new();
    for session_id in ids {
        let last = session_id.trim().rsplit(':').next().unwrap_or("").trim();
        let native = live_map.get(&session_id).is_some();
        if !native && !crate::cursor_identity::looks_like_composer_id(last) {
            continue;
        }
        let Some(entry) = live_map.get(if native { session_id.as_str() } else { last }) else {
            continue;
        };
        let unified = crate::autochat::normalize_composer_mode(
            entry.get("unifiedMode").and_then(Value::as_str),
        );
        let model_name = entry
            .pointer("/modelConfig/modelName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let mut row = json!({
            "unifiedMode": unified,
            "generating": entry.get("generating").and_then(Value::as_bool).unwrap_or(false),
        });
        if !model_name.is_empty() {
            row["modelName"] = json!(model_name);
        }
        row["pendingDecision"] = entry["pendingDecision"].clone();
        if entry["decisions"].is_array(){row["decisions"]=entry["decisions"].clone();row["decisionCount"]=entry["decisionCount"].clone();}
        out.insert(if native { session_id } else { last.to_string() }, row);
    }
    Value::Object(out)
}

/// 镜像订阅者标签：一台手机一个，断线整体摘除。
pub(crate) fn mirror_tag(client_id: &str) -> String {
    format!("mobile:{client_id}")
}

/// 把队列整份写到 `persist_path`（`{ sessionId: [{id,text,ts}] }`）。先写 `.tmp` 再改名，
/// 崩在半路也不会留下半个 JSON。用户变更必须检查返回值并回滚；已受理的
/// 发送核账保留不可重放状态，不能因本地持久化失败倒退成 queued。
fn persist_outbox(inner: &Inner)->bool {
    let Some(path) = inner.persist_path.as_ref() else {
        return true;
    };
    let mut doc = serde_json::Map::new();
    doc.insert("_owner".into(),json!(inner.auth_owner));
    let mut account_receipts=inner.account_delivery_receipts.clone();
    account_receipts.insert(account_key(&inner.auth_owner),inner.outbox_delivery_receipts.clone());
    doc.insert("_accountReceipts".into(),json!(account_receipts));
    doc.insert("_fingerprints".into(),json!(inner.delivery_fingerprints));
    if !inner.legacy_outbox.is_null() { doc.insert("_legacyOutbox".into(),inner.legacy_outbox.clone()); }
    for (session_id, queue) in inner.outbox.iter() {
        if queue.is_empty() {
            continue;
        }
        let items: Vec<Value> = queue
            .iter()
            .map(|item| {
                let mut row = json!({ "id": item.id,"deliveryId":item.delivery_id,"status":item.status,"error":item.error,"text": item.text, "ts": item.ts,"owner":item.owner });
                if item.recycle_generation != 0 {
                    row["recycleGeneration"] = json!(item.recycle_generation);
                    row["lifecycleRevision"] = json!(item.lifecycle_revision);
                }
                if !item.images.is_empty() {
                    row["images"] = json!(item.images);
                }
                row
            })
            .collect();
        doc.insert(session_id.clone(), Value::Array(items));
    }
    if !inner.outbox_delivery_receipts.is_empty(){doc.insert("_deliveryReceipts".into(),json!(inner.outbox_delivery_receipts));}
    if !inner.outbox_hold.is_empty(){doc.insert("_holds".into(),json!(inner.outbox_hold));}
    if let Err(error)=crate::account_vault::durable_write(path,Value::Object(doc).to_string().as_bytes()) {
        eprintln!("[mobile] persist outbox failed: {error}");return false;
    }
    true
}

/// 推送账本落盘。与 outbox 一样失败只记日志：账本本体仍在内存，下次变更再写。
fn persist_push(inner: &Inner) {
    let Some(path) = inner.push_path.as_ref() else {
        return;
    };
    if let Err(e) = inner.push.save(path) {
        eprintln!("[push] {e}");
    }
}

fn autonomy_notice_target(sub: &push::Subscription) -> MobileNoticeTarget {
    use sha2::{Digest, Sha256};
    let binding = json!([
        sub.owner, sub.user_id, sub.workspace_id, sub.binding_generation,
        sub.client, sub.endpoint, sub.p256dh, sub.auth
    ]);
    let recipient = json!([account_key(&sub.owner), sub.user_id, sub.workspace_id, sub.client]);
    MobileNoticeTarget {
        binding_key: format!("{:x}", Sha256::digest(binding.to_string())),
        recipient_key: format!("{:x}", Sha256::digest(recipient.to_string())),
    }
}

/// 推给 Service Worker 的载荷：SW 原样拿 `title` / `body` 弹通知，`tag` 让同会话的通知就地替换，
/// `sessionId` 供点击深链。`notice` 是 `bridge::reply_notice_from_store` 的形状。
fn push_payload_for_turn(notice: &Value) -> Vec<u8> {
    let session_id = notice
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let title = notice
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("Linger · {t}"))
        .unwrap_or_else(|| "Linger".to_string());
    let body = notice.get("body").and_then(Value::as_str).unwrap_or("");
    serde_json::to_vec(&json!({
        "title": title,
        "body": if body.is_empty() { "回来了，等你回复" } else { body },
        "tag": format!("linger-turn-{session_id}"),
        "sessionId": session_id,
    }))
    .unwrap_or_default()
}

/// 读回落盘的队列。文件缺失 = 空；解析不了也当空并记日志（别为一份坏文件把服务拖死）。
fn load_outbox(path: &std::path::Path) -> HashMap<String, VecDeque<Queued>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return HashMap::new(),
    };
    let doc: Value = match serde_json::from_str(&raw) {
        Ok(doc) => doc,
        Err(e) => {
            eprintln!(
                "[mobile] outbox file unreadable {}: {e}; starting empty",
                path.display()
            );
            return HashMap::new();
        }
    };
    let mut out = HashMap::new();
    let Some(sessions) = doc.as_object() else {
        return out;
    };
    for (session_id, items) in sessions {
        let queue: VecDeque<Queued> = items
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.as_str()?.to_string();
                        let text = item.get("text")?.as_str()?.to_string();
                        let ts = item.get("ts").and_then(Value::as_i64).unwrap_or(0);
                        let images = item
                            .get("images")
                            .and_then(Value::as_array)
                            .map(|list| {
                                list.iter()
                                    .filter(|image| {
                                        image.get("data").and_then(Value::as_str).is_some()
                                    })
                                    .cloned()
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(Queued {
                            owner:item["owner"].as_str().unwrap_or_default().into(),
                            recycle_generation: item["recycleGeneration"].as_u64().unwrap_or(0),
                            lifecycle_revision: item["lifecycleRevision"].as_u64().unwrap_or(0),
                            delivery_id:item.get("deliveryId").and_then(Value::as_str).unwrap_or(&id).to_owned(),
                            status:if item["status"].as_str().unwrap_or("queued")=="queued"{"queued"}else{"unknown"}.into(),
                            error:item["error"].as_str().map(str::to_owned),
                            id,
                            text,
                            ts,
                            images,
                        })
                    })
                    .take(OUTBOX_MAX_PER_SESSION)
                    .collect()
            })
            .unwrap_or_default();
        if !queue.is_empty() {
            out.insert(session_id.clone(), queue);
        }
    }
    out
}

fn sse_frame(event: &str, payload: &Value) -> String {
    // serde_json 的紧凑序列化不含换行，data 一行装得下。
    format!("event: {event}\ndata: {payload}\n\n")
}

// ---------------------------------------------------------------------------
// 按客户端视角裁剪的状态帧
// ---------------------------------------------------------------------------

/// 手机帧的形状。与桌面 `app_state_json` 的区别只有一个：**按视角裁剪**——
/// 会话列表只带元数据，正在看的那个会话才带全量消息。桌面 IPC 每帧推整库无所谓，
/// Wi-Fi 不行（几十个会话 × 每会话最多 `max_messages` 条，全量帧到 MB 级）。
///
/// 回复中 / 等待回复的会话额外带 `lastMessage`（图片的 data URL 换成「[图片]」）。
/// 人在列表里点进去时，手机已经有最新一条，不必等整段历史传完才看见回复。
///
/// `waitSnapshot` 直接复用 [`WaitState::snapshot`]：它本来就按「活动会话」参数出
/// front / pendingWaits，同时带全局三张表（sessionQueueCounts / sessionRuntimeStatuses /
/// cursorComposerStatuses），手机的侧栏红点与镜像入口靠它们。
pub fn mobile_state_json(store: &Store, wait: &WaitState, view: Option<&str>) -> Value {
    mobile_view_state(store, wait, view, None)
}

fn unavailable_compose_workspaces(store: &Store) -> Vec<String> {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    let paths: BTreeSet<String> = store.read(|data| {
        data.sessions.sessions.iter()
            .filter(|session| session.workspace_is_authoritative() && crate::session_list::visible(session, account.as_deref()))
            .filter_map(|session| session.workspace.as_deref())
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect()
    });
    paths.into_iter()
        .filter(|path| !std::path::Path::new(path).is_dir())
        .collect()
}

fn mobile_view_state(store: &Store, wait: &WaitState, view: Option<&str>, known_history: Option<&str>) -> Value {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    mobile_view_state_for_account(store, wait, view, known_history, account.as_deref())
}

fn mobile_view_state_for_account(store: &Store, wait: &WaitState, view: Option<&str>, known_history: Option<&str>, account: Option<&str>) -> Value {
    let (mut sessions, mut active_session, followup_enabled, busy_auto, busy_delay_ms, hidden, recycle_versions) = store.read(|d| {
        let (visible, hidden): (Vec<_>, Vec<_>) = d.sessions.sessions.iter().partition(|row| crate::session_list::visible(row, account));
        let metas: Vec<Value> = visible.iter().map(|row| session_meta(row)).collect();
        let active = view
            .and_then(|id| visible.into_iter().find(|s| s.id == id))
            .map(|session| {
                let revision = mobile_history_revision(session);
                let mut row = if known_history == Some(revision.as_str()) {
                    let mut fields = crate::commands::session_state_fields(session);
                    fields["historyUnchanged"] = json!(true);
                    fields
                } else {
                    crate::commands::session_state_json(session)
                };
                row["historyRevision"] = json!(revision);
                row
            });
        let busy = serde_json::to_value(&d.settings.busy_auto).unwrap_or(Value::Null);
        let delay = crate::busy_auto::session_delay_ms(&d.settings.busy_auto, view.unwrap_or(""));
        (metas, active, d.settings.followup_enabled, busy, delay,
            hidden.into_iter().map(|row| row.id.clone()).collect::<BTreeSet<_>>(),
            json!(d.sessions.visible_recycle_versions(account)))
    });
    let view = view.filter(|id| !hidden.contains(*id));
    // Same overlay as desktop app_state_json: Grok Bot has no ACP wait queue, so
    // inject waitingUser when Bot+CDP are up. Without this, mobile SSE frames never
    // show online / replying for grokbot (desktop get_state already did).
    let mut wait_snapshot = wait.snapshot(view);
    crate::platforms::chatgpt_native::overlay_runtime_statuses(store, &mut wait_snapshot);
    // `_with` does not import the transcript. Phone polls never go through
    // `app_state_json`, so reconcile here or a fresh replica stays invisible
    // until the next desktop push. One desktop read still feeds both the
    // per-session cdpUp stamps and the top-level cdpConnected chip.
    crate::platforms::grok_bot::maybe_reconcile_active_session(store);
    let desktop = crate::platforms::grok_bot::cached_desktop_status();
    crate::platforms::grok_bot::overlay_runtime_statuses_into_wait_snapshot_with(
        store,
        &mut wait_snapshot,
        &desktop,
    );
    crate::session_list::scope_wait_snapshot(&mut wait_snapshot, &hidden);
    crate::platforms::antigravity_desktop::project_stop_targets(store, wait, view, &mut wait_snapshot);
    attach_open_turn_tails(&mut sessions, &wait_snapshot, store);
    // 分支是检出状态，不进 sessions.json。列表元数据和打开中的全量帧都带上，
    // 手机副标题才能在全量历史还没到时就写出「项目 · 分支」。
    let chatgpt_accounts = crate::client_accounts::chatgpt_account_overview(store);
    for session in sessions.iter_mut().chain(active_session.as_mut()) {
        if let Some(path) = session["workspace"].as_str() {
            if let Some(project) = store.workflow_groups.read().project_for(path) {
                session["projectWorkspace"] = json!(project);
            }
        }
        stamp_git_branch(session);
        chatgpt_accounts.stamp_session(session);
    }
    let quota = crate::quota::cached_json();
    let compose_catalog_scopes = crate::platforms::chatgpt_native::compose_catalog_scopes(store, &quota["chatgpt"]);
    let mut frame = json!({
        "sessions": sessions,
        "viewSessionId": view,
        "activeSession": active_session,
        "stoppableSessionIds":crate::platforms::chatgpt_native::public_stoppable_ids(store,Some(wait)),
        "waitSnapshot": wait_snapshot,
        "followupEnabled": followup_enabled,
        "busyAuto": busy_auto,
        "busyAutoDelayMs": busy_delay_ms,
        "bridgeConnected": wait.bridge_connected(),
        "cdpConnected": desktop.cdp_up,
        "chatgptPortUp": crate::platforms::chatgpt_desktop::cached_port_up(),
        "antigravityPortUp": crate::platforms::antigravity_desktop::port_open(crate::platforms::antigravity_desktop::cdp_port()),
        "antigravityRepairSupported": cfg!(any(windows, target_os = "macos")),
        "antigravityQuotaRepairSupported": cfg!(any(windows, target_os = "macos")),
        "accountQuota": quota,
        "chatgptActiveAccount": chatgpt_accounts.active_json(),
        "chatgptComposeCatalogScopes": compose_catalog_scopes,
        "quickCommandsRev": crate::quick_commands::published_rev(),
        "sessionRecycleVersions": recycle_versions,
        "sessionClients": crate::client_catalog::session_clients(store),
        "ts": now_ms(),
    });
    crate::session_list::attach(store, &mut frame, account);
    frame
}

/// 和手机 `lingerMobileWorkspaceIsAuthoritative` 同一条：只有会显示项目名的会话才读 git。
fn phone_shows_project(id: &str, source: Option<&str>) -> bool {
    match source {
        Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE) => true,
        Some(crate::store::WORKSPACE_SOURCE_REPORTED) => false,
        _ => !crate::cursor_identity::looks_minted(id),
    }
}

/// 手机新建页的 Cursor 窗口行。分支挂在窗口自己的项目路径上，不要求已经有会话。
fn attach_client_branches(rows: &mut [Value]) {
    for row in rows {
        let Some(obj) = row.as_object_mut() else {
            continue;
        };
        let path = obj
            .get("workspacePaths")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let branch = if path.is_empty() {
            None
        } else {
            git_branch::cached_branch(path)
        };
        obj.insert(
            "gitBranch".into(),
            match branch {
                Some(name) => Value::String(name),
                None => Value::Null,
            },
        );
    }
}

fn stamp_git_branch(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    let source = obj
        .get("workspaceSource")
        .and_then(Value::as_str)
        .or_else(|| obj.get("workspace_source").and_then(Value::as_str));
    let workspace = obj
        .get("workspace")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let branch = if !workspace.is_empty() && phone_shows_project(id, source) {
        git_branch::cached_branch(workspace)
    } else {
        None
    };
    obj.insert(
        "gitBranch".into(),
        match branch {
            Some(name) => Value::String(name),
            None => Value::Null,
        },
    );
}

fn session_meta(session: &Session) -> Value {
    let last = session.messages.last();
    json!({
        "id": session.id,
        "title": session.display_title(),
        "pinned": session.pinned,
        // 会话盖的工作区章（桌面侧栏按它分组，手机列表照同一份分）。没盖过 = null，
        // 前端归到「未归类」。
        "workspace": session.workspace,
        "workspaceSource": session.workspace_source,
        "messageCount": session.messages.len(),
        "lastRole": last.map(|m| m.role.clone()),
        "lastTs": last.map(|m| m.ts),
        "lastPreview": session.display_messages(session.messages.len().saturating_sub(1)).next().map(|m| preview(&m.body)),
        "platform": session.extra.get("platform").cloned().unwrap_or(Value::Null),
        "clientForm": crate::client_catalog::session_form(session),
        "chatgptTransport": session.extra.get("chatgptTransport").cloned().unwrap_or(json!("desktop")),
        "chatgptClientAccountBinding": session.extra.get(crate::platforms::chatgpt_native::ACCOUNT_BINDING)
            .and_then(|v| v["id"].as_str())
            .map(|id| json!({"id": id})),
        "chatgptLifecycle": session.extra.get(crate::platforms::chatgpt_lifecycle::FIELD),
        "sessionAutonomyMode": session.extra.get("sessionAutonomyMode").and_then(Value::as_str)
            .filter(|mode| matches!(*mode, "unattended" | "auto_reply" | "off")),
        "sessionAutonomyRevision":session.extra.get("sessionAutonomyRevision").cloned().unwrap_or(Value::Null),
        "sessionAutonomyTodo":session.extra.get("sessionAutonomyTodo").cloned().unwrap_or(Value::Null),
        "sessionAutonomyVisible":session.extra.get("sessionAutonomyVisible").cloned().unwrap_or(Value::Null),
        "sessionAutonomyAttention":session.extra.get("sessionAutonomyAttention").and_then(Value::as_str),
        // Grok Bot：桌面侧栏按 Bot Agent 分组；手机同字段才能对齐。
        "botAgentId": session.extra.get("botAgentId").cloned().unwrap_or(Value::Null),
        "botAgentName": session.extra.get("botAgentName").cloned().unwrap_or(Value::Null),
        "botAccountId": session.extra.get("botAccountId").cloned().unwrap_or(Value::Null),
        "grokMode": session.extra.get("preferredMode").cloned().unwrap_or(Value::Null),
        // 列表帧不带消息，模型芯片却要在 /api/session-model 回来前就有字。
        "preferredModel": session.extra.get("preferredModel").cloned().unwrap_or(Value::Null),
        "preferredEffort": session.extra.get("preferredEffort").cloned().unwrap_or(Value::Null),
        "preferredServiceTier": session.extra.get("preferredServiceTier").cloned().unwrap_or(Value::Null),
        "claudeModes": session.extra.get("claudeModes").cloned().unwrap_or(Value::Null),
        "claudeModels": session.extra.get("claudeModels").cloned().unwrap_or(Value::Null),
    })
}

fn mobile_history_revision(session: &Session) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    static HASHER: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
    // Includes message order, edited bodies and attachments. A host restart invalidates validators.
    format!("{:016x}", HASHER.get_or_init(RandomState::new).hash_one(&session.messages))
}

// Read only this conversation before the phone requests global state and execution.
// Older phones understand partial pages only and expect a regular frame for short histories.
fn stored_recent_history(store: &Store, id: &str, allow_complete: bool) -> Option<Value> {
    const LARGE_HISTORY: usize = 128 * 1024;
    const PAGE_BYTES: usize = 32 * 1024;
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    store.read(|data| {
        let session = data.sessions.sessions.iter().find(|s| s.id == id && crate::session_list::visible(s, account.as_deref()))?;
        let messages = &session.messages;
        if !allow_complete && (messages.len() < 2 || messages.iter().map(|m| m.body.len()).sum::<usize>() < LARGE_HISTORY) {
            return None;
        }
        // A bounded writer also accounts for JSON escaping and legacy extra
        // fields without allocating a second copy of a multi-megabyte image.
        let mut buffer = [0u8; PAGE_BYTES];
        let mut available = &mut buffer[..];
        let mut start = messages.len();
        for message in messages.iter().rev() {
            if message.body.len() > available.len()
                || serde_json::to_writer(&mut available, message).is_err()
            {
                break;
            }
            start -= 1;
        }
        if start == messages.len() || start == 0 {
            if !allow_complete { return None; }
            // A newest message larger than the page budget must cross the wire only once.
            start = 0;
        } else {
            start = start.max(messages.len().saturating_sub(12));
        }
        let recent: Vec<_> = session.display_messages(start).collect();
        let mut page = json!({ "id": id, "messageCount": messages.len(), "messages": recent });
        if start == 0 {
            page["historyRevision"] = json!(mobile_history_revision(session));
        }
        Some(page)
    })
}

/// 列表帧里一条回复的文字上限。再长的正文仍由打开会话时的全量帧补齐。
const LIST_TAIL_CHARS: usize = 48_000;

/// 回复中、以及真正在等用户的会话，列表帧带上最后一条。空闲在线不算。
fn list_carries_last_message(status: &Value) -> bool {
    let Some(name) = status.get("status").and_then(Value::as_str) else {
        return false;
    };
    if name == "replying" {
        return true;
    }
    name == "waitingUser" && status.get("idleOnline").and_then(Value::as_bool) != Some(true)
}

fn attach_open_turn_tails(sessions: &mut [Value], wait_snapshot: &Value, store: &Store) {
    let Some(table) = wait_snapshot
        .get("sessionRuntimeStatuses")
        .and_then(Value::as_object)
    else {
        return;
    };
    let open: Vec<&str> = table
        .iter()
        .filter(|(_, status)| list_carries_last_message(status))
        .map(|(id, _)| id.as_str())
        .collect();
    if open.is_empty() {
        return;
    }
    store.read(|data| {
        for meta in sessions.iter_mut() {
            let Some(id) = meta.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !open.iter().any(|item| *item == id) {
                continue;
            }
            let Some(tail) = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .and_then(last_message_tail)
            else {
                continue;
            };
            if let Some(obj) = meta.as_object_mut() {
                obj.insert("lastMessage".into(), tail);
            }
        }
    });
}

fn last_message_tail(session: &Session) -> Option<Value> {
    let index = session.messages.len().checked_sub(1)?;
    let (stored, dispatch) = session.messages_with_dispatch(index).next()?;
    let message = stored.display(dispatch, session.autonomy_delivery_check()(stored));
    let (body, image_preview_count) = list_tail_body(&message.body);
    let mut tail = json!({
        "id": message.id,
        "role": message.role,
        "ts": message.ts,
        "body": body,
        "imagePreviewCount": image_preview_count,
    });
    if let Some(dispatch) = message.workflow_dispatch_id() {
        tail["workflowDispatchId"] = json!(dispatch);
    }
    if let Some(dispatch) = dispatch.filter(|_| message.body != stored.body) {
        tail["workflowResultDispatchId"] = json!(dispatch);
    }
    if message.extra.get("autonomyControl") == Some(&Value::Bool(true)) {
        tail["autonomyControl"] = json!(true);
        if let Some(identity) = message.extra.get("autonomyIdentity") { tail["autonomyIdentity"] = identity.clone(); }
    }
    let followups = crate::store::followups_of(&message);
    if !followups.is_empty() {
        if let Some(obj) = tail.as_object_mut() {
            obj.insert(
                "followups".into(),
                Value::Array(followups.into_iter().map(Value::String).collect()),
            );
        }
    }
    Some(tail)
}

/// 去掉内嵌图片的 data URL。列表帧要能在点开前就把回复文字送到手机，
/// 但不能把每张图的 base64 再塞进每一次列表推送。返回正文开头的附件占位数，
/// 便于手机区分附图与用户实际输入的「[图片]」。
fn list_tail_body(body: &str) -> (String, usize) {
    let mut out = String::new();
    let mut rest = body;
    let mut leading_images = true;
    let mut image_preview_count = 0;
    while let Some(start) = rest.find("![") {
        let suffix = rest[start..]
            .split_once("](data:image/")
            .and_then(|(_, data)| data.split_once(')'))
            .map(|(_, suffix)| suffix);
        if let Some(suffix) = suffix {
            let prefix = &rest[..start];
            leading_images &= if image_preview_count == 0 {
                prefix.is_empty()
            } else {
                matches!(prefix, "\n\n" | "\r\n\r\n")
            };
            if leading_images {
                image_preview_count += 1;
            }
            out.push_str(prefix);
            out.push_str("[图片]");
            rest = suffix;
            continue;
        }
        leading_images = false;
        out.push_str(&rest[..start + 2]);
        rest = &rest[start + 2..];
    }
    out.push_str(rest);
    if out.chars().count() > LIST_TAIL_CHARS {
        out = out.chars().take(LIST_TAIL_CHARS).collect();
    }
    (out, image_preview_count)
}

/// 首个非空、非图片的行，截 [`PREVIEW_CHARS`] 个字符；只有图片的消息给「[图片]」。
///
/// 图片在 body 里是 `![name](data:image/…;base64,…)` 整行（`wait::markdown_body_with_images`），
/// 拿它当预览就是一截 base64。
fn preview(body: &str) -> String {
    let mut saw_image = false;
    let line = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| {
            let is_image = line.starts_with("![") && line.contains("](data:image/");
            saw_image |= is_image;
            !is_image
        });
    match line {
        Some(line) => line.chars().take(PREVIEW_CHARS).collect(),
        None if saw_image => "[图片]".into(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// token 与局域网地址
// ---------------------------------------------------------------------------

/// 32 字节 OS CSPRNG → 64 位十六进制。直接声明系统接口，不为一把随机数加 crate。
pub fn generate_token() -> Result<String, String> {
    let mut buf = [0u8; 32];
    os_random(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn os_random(buf: &mut [u8]) -> Result<(), String> {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut core::ffi::c_void,
            buffer: *mut u8,
            length: u32,
            flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("BCryptGenRandom NTSTATUS=0x{status:08X}"))
    }
}

#[cfg(not(windows))]
fn os_random(buf: &mut [u8]) -> Result<(), String> {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .map_err(|e| format!("read /dev/urandom: {e}"))
}

/// 手机同一 Wi-Fi 能打开的 IPv4。
///
/// UDP connect 只反映默认路由。sing-box / Clash 一类 TUN 抢走默认路由后，
/// 配对码会写成手机路由不到的虚拟地址，页面一直停在连接中。
/// 先在「已连通、有硬件、有物理网口」的网卡里挑；默认路由若就落在这些网卡上，仍用它。
/// 一块都没有时才退回默认路由，避免枚举失败时码直接消失。
pub fn lan_ip() -> Option<String> {
    choose_lan_ip(routed_lan_ipv4().as_deref(), &physical_lan_candidates())
}

fn routed_lan_ipv4() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(("223.5.5.5", 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if ipv4_usable(ip) => Some(ip.to_string()),
        _ => None,
    }
}

fn ipv4_usable(ip: std::net::Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() && !ip.is_broadcast()
}

#[derive(Clone, Debug)]
struct LanCandidate {
    ip: String,
    index: u32,
    dhcp: bool,
}

/// `routed` 是内核默认路由的源地址。它若属于物理网卡就用它；
/// 否则在物理网卡里优先 DHCP，再按接口序号取稳定的一块。
fn choose_lan_ip(routed: Option<&str>, physical: &[LanCandidate]) -> Option<String> {
    let mut usable: Vec<&LanCandidate> = physical
        .iter()
        .filter(|c| {
            c.ip.parse::<std::net::Ipv4Addr>()
                .ok()
                .is_some_and(ipv4_usable)
        })
        .collect();
    if let Some(routed) = routed {
        if usable.iter().any(|c| c.ip == routed) {
            return Some(routed.to_string());
        }
    }
    usable.sort_by_key(|c| (!c.dhcp, c.index, c.ip.as_str()));
    if let Some(best) = usable.first() {
        return Some(best.ip.clone());
    }
    routed
        .filter(|ip| {
            ip.parse::<std::net::Ipv4Addr>()
                .ok()
                .is_some_and(ipv4_usable)
        })
        .map(|ip| ip.to_string())
}

#[cfg(target_os = "macos")]
fn physical_lan_candidates() -> Vec<LanCandidate> {
    macos_physical_lan()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn physical_lan_candidates() -> Vec<LanCandidate> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn macos_physical_lan() -> Vec<LanCandidate> {
    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *mut i8,
        ifa_flags: u32,
        ifa_addr: *mut SockAddr,
        ifa_netmask: *mut SockAddr,
        ifa_dstaddr: *mut SockAddr,
        ifa_data: *mut core::ffi::c_void,
    }
    #[repr(C)]
    struct SockAddr {
        sa_len: u8,
        sa_family: u8,
        sa_data: [u8; 14],
    }
    extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> i32;
        fn freeifaddrs(ifa: *mut IfAddrs);
    }
    const AF_INET: u8 = 2;
    const IFF_UP: u32 = 0x1;
    const IFF_LOOPBACK: u32 = 0x8;

    unsafe {
        let mut head = std::ptr::null_mut();
        if getifaddrs(&mut head) != 0 || head.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cursor = head;
        let mut index = 0u32;
        while !cursor.is_null() {
            let row = &*cursor;
            index = index.saturating_add(1);
            if !row.ifa_name.is_null()
                && row.ifa_flags & IFF_UP != 0
                && row.ifa_flags & IFF_LOOPBACK == 0
                && !row.ifa_addr.is_null()
            {
                let name = std::ffi::CStr::from_ptr(row.ifa_name).to_string_lossy();
                let addr = &*row.ifa_addr;
                if crate::host::macos_iface_is_physical(&name) && addr.sa_family == AF_INET {
                    let octets = &addr.sa_data[2..6];
                    let ip = std::net::Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]);
                    if ipv4_usable(ip) {
                        out.push(LanCandidate {
                            ip: ip.to_string(),
                            index,
                            dhcp: false,
                        });
                    }
                }
            }
            cursor = row.ifa_next;
        }
        freeifaddrs(head);
        out
    }
}

#[cfg(windows)]
fn physical_lan_candidates() -> Vec<LanCandidate> {
    physical_lan_candidates_win().unwrap_or_default()
}

/// `MIB_IF_ROW2` / `MIB_UNICASTIPADDRESS_ROW` 的布局按 Windows 10.0.26100 头文件
/// 对过：表头是 ULONG，第一行从第 8 字节开始。只认 Up + HardwareInterface + ConnectorPresent，
/// 这样 sing-box TUN、VMware、Hyper-V、Wintun 都进不了配对码。
#[cfg(windows)]
fn physical_lan_candidates_win() -> Option<Vec<LanCandidate>> {
    const IF_ROW: usize = 1352;
    const IF_FLAGS: usize = 1152;
    const IF_OPER: usize = 1156;
    const IP_ROW: usize = 80;
    const OPER_UP: u32 = 1;
    const DAD_PREFERRED: u32 = 4;
    const PREFIX_DHCP: u32 = 3;
    const AF_INET: u16 = 2;

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIfTable2(table: *mut *mut u8) -> u32;
        fn GetUnicastIpAddressTable(family: u16, table: *mut *mut u8) -> u32;
        fn FreeMibTable(memory: *mut u8);
    }

    struct Mib(*mut u8);
    impl Drop for Mib {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { FreeMibTable(self.0) }
            }
        }
    }

    unsafe fn u32_at(p: *const u8, off: usize) -> u32 {
        u32::from_ne_bytes(std::ptr::read_unaligned(p.add(off).cast::<[u8; 4]>()))
    }

    unsafe {
        let mut raw = std::ptr::null_mut();
        if GetIfTable2(&mut raw) != 0 || raw.is_null() {
            return None;
        }
        let ifs = Mib(raw);
        let n = u32_at(ifs.0, 0) as usize;
        if n > 4096 {
            return None;
        }
        let mut live = Vec::new();
        for i in 0..n {
            let row = ifs.0.add(8 + i * IF_ROW);
            let flags = *row.add(IF_FLAGS);
            let hardware = flags & 1 != 0;
            let connector = flags & 4 != 0;
            if u32_at(row, IF_OPER) == OPER_UP && hardware && connector {
                live.push(u32_at(row, 8));
            }
        }

        let mut raw_ip = std::ptr::null_mut();
        if GetUnicastIpAddressTable(AF_INET, &mut raw_ip) != 0 || raw_ip.is_null() {
            return None;
        }
        let ips = Mib(raw_ip);
        let n_ip = u32_at(ips.0, 0) as usize;
        if n_ip > 4096 {
            return None;
        }
        let mut out = Vec::new();
        for i in 0..n_ip {
            let row = ips.0.add(8 + i * IP_ROW);
            let family = u16::from_ne_bytes(std::ptr::read_unaligned(row.cast::<[u8; 2]>()));
            if family != AF_INET {
                continue;
            }
            let index = u32_at(row, 40);
            if !live.contains(&index) {
                continue;
            }
            if u32_at(row, 64) != DAD_PREFERRED {
                continue;
            }
            let octets = std::ptr::read_unaligned(row.add(4).cast::<[u8; 4]>());
            let ip = std::net::Ipv4Addr::from(octets);
            if !ipv4_usable(ip) {
                continue;
            }
            out.push(LanCandidate {
                ip: ip.to_string(),
                index,
                dhcp: u32_at(row, 44) == PREFIX_DHCP,
            });
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// 生命周期：按 Settings 起停
// ---------------------------------------------------------------------------

/// 让运行状态跟上 Settings。幂等：启动时与每次 `update_settings` 后都调。
///
/// - 开启且还没跑 → 生成缺失的 token（回写 settings.json）并 bind；
/// - 关闭 → 软停（403 + 断 SSE + 停中继）；
/// - 端口改了但已在跑 → 只能等重启，日志里说清楚；
/// - 手机同步开着且已登录 → 向账号保险库绑定的中继出站。
///   局域网监听不因中继而关。旧的 `mobileRelaySecret` 仍留在设置里，pull 不再用它。
pub fn apply_from_settings(app: &tauri::AppHandle) {
    use tauri::Manager;
    let store = app.state::<Store>();
    let state = app.state::<MobileState>();
    let mut relay_origin = relay::PUBLIC_RELAY_URL.to_owned();
    if let Some(vault)=app.try_state::<crate::account_vault::AccountVault>() {
        if !vault.ready() { state.pause_account(); return; }
        match vault.snapshot() { Ok(data)=>relay_origin=data.relay_origin, Err(_)=>{state.pause_account();return;} }
    }
    let (enabled, port, mut token, account_session) = store.read(|d| {
        (
            d.settings.mobile_sync_enabled,
            clamp_port(d.settings.mobile_sync_port),
            d.settings.mobile_sync_token.clone(),
            d.settings.mobile_account_session.clone(),
        )
    });
    state.inner.lock().expect("mobile lock").relay_origin=relay_origin.clone();

    if enabled && token.is_empty() {
        match generate_token() {
            Ok(fresh) => {
                token = fresh.clone();
                let mut settings = store.read(|d| d.settings.clone());
                settings.mobile_sync_token = fresh;
                if let Err(e) = store.op_update_settings(settings) {
                    eprintln!("[mobile] persist token failed: {e}");
                }
            }
            Err(e) => {
                eprintln!("[mobile] token 生成失败，拒绝开启: {e}");
                state.configure(false, String::new());
                return;
            }
        }
    }

    // 队列落盘目录 = sessions.json 所在目录。要在 configure 之前接上：关开关那一下会清队列并落盘，
    // 得知道往哪写；开着时启动则先把上次的队列读回来。
    state.set_persist_dir(store.dir());
    if let Some(vault)=app.try_state::<crate::account_vault::AccountVault>() {
        if let Err(error)=vault.snapshot().and_then(|data|state.install_account(&data)) {vault.suspend(&store);state.pause_account();eprintln!("[account] runtime recovery required: {error}");return;}
    }
    if let Err(error)=state.configure_checked(enabled, token){eprintln!("[mobile] apply settings failed: {error}");return;}
    if let Err(error)=state.configure_security(store.read(|d|d.settings.mobile_e2ee_required)){state.pause_account();eprintln!("[mobile] security configuration failed: {error}");return;}
    if !enabled {
        return;
    }
    state.ensure_relay(
        Arc::new(TauriHost(app.clone())),
        RelayConfig::from_settings(enabled, &relay_origin, &account_session),
    );
    if let Some(bound) = state.port() {
        if bound != port {
            eprintln!("[mobile] 端口已改为 {port}，当前仍监听 {bound}，重启应用后生效");
        }
        return;
    }
    if !state.try_claim_start() {
        return;
    }
    match start_with(
        state.inner_clone(),
        Arc::new(TauriHost(app.clone())),
        "0.0.0.0",
        port,
    ) {
        Ok(server) => eprintln!("[mobile] http listening on 0.0.0.0:{}", server.port),
        Err(e) => {
            state.abort_start();
            eprintln!("[mobile] startup failed: {e}");
        }
    }
}

impl MobileState {
    /// `apply_from_settings` 里从 `State<MobileState>` 拿不到具名 clone 的语法糖。
    fn inner_clone(&self) -> MobileState {
        self.clone()
    }
}

fn clamp_port(raw: f64) -> u16 {
    if raw.is_finite() && (1.0..=65535.0).contains(&raw) {
        raw as u16
    } else {
        DEFAULT_MOBILE_PORT
    }
}

// ---------------------------------------------------------------------------
// HTTP + SSE 服务
// ---------------------------------------------------------------------------

/// 手机 Web 的静态资源，明文手写（区别于混淆的 `frontend/`），编译进二进制。
const INDEX_HTML: &str = include_str!("web/index.html");
const APP_CSS: &str = include_str!("web/app.css");
const APP_JS: &str = include_str!("web/app.js");
const ARTIFACT_JS: &str = include_str!("../../../frontend/assets/linger-artifacts.js");
const ARTIFACT_CSS: &str = include_str!("../../../frontend/assets/linger-artifacts.css");
/// 锁屏提醒（Web Push）的页面侧与 Service Worker。SW 只管通知、不带 fetch 处理器。
const PUSH_JS: &str = include_str!("web/push.js");
const SW_JS: &str = include_str!("web/sw.js");
const MANIFEST: &str = include_str!("web/manifest.webmanifest");
const PAIR_HTML: &str = include_str!("web/pair.html");
/// qrcode-generator 1.4.4（Kazuhiko Arase，MIT），vendor 的单文件原样入库：
/// 配对页在本地画二维码，不外发任何请求。
const QRCODEGEN_JS: &str = include_str!("web/qrcodegen.js");
/// markdown-it 15.0.1 UMD（MIT），vendor 单文件：手机气泡与桌面助手气泡用同一套解析器，
/// 图片 / 表格 / 列表 / 代码块等类型才能与 PC 显示一致。`html:false` 由 app.js 设置。
const MARKDOWN_IT_JS: &str = include_str!("web/markdown-it.umd.min.js");
/// 图标复用桌面前端那份，免得两处各存一张对不上的。
const ICON_PNG: &[u8] = include_bytes!("../../../frontend/assets/linger-icon.png");

/// 手机端局域网入口地址。token 同时放在 query 和 fragment：
/// 只认 fragment 的页面、以及会丢掉 `#` 的扫码器，都能拿到配对凭据。
pub fn app_url(state: &MobileState) -> Option<String> {
    let port = state.port()?;
    let ip = lan_ip()?;
    let token = state.token();
    // query 和 fragment 都带上：系统相机、微信有的会丢掉 # 后面的片段，只留 ?k= 仍能配对。
    (!token.is_empty()).then(|| format!("http://{ip}:{port}/?k={token}#k={token}"))
}

/// 手机端远程入口：中继根地址。登录用的是账号，地址里不再放桌面 token。
pub fn remote_app_url(state: &MobileState) -> Option<String> {
    state.relay_config().map(|config| config.app_url())
}

/// 桌面自己打开配对页用的 loopback 地址（`?k=` 让 `/pair` 过 token 校验）。
/// 服务没在跑或还没 token 就是 None——配对页此时也画不出任何码。
pub fn pair_url(state: &MobileState) -> Option<String> {
    if !state.enabled() {
        return None;
    }
    let port = state.port()?;
    let token = state.token();
    (!token.is_empty()).then(|| format!("http://127.0.0.1:{port}/pair?k={token}"))
}

pub struct MobileServer {
    pub port: u16,
}

pub fn start_with(
    state: MobileState,
    host: Arc<dyn MobileHost>,
    bind_addr: &str,
    port: u16,
) -> Result<MobileServer, String> {
    let listener = TcpListener::bind((bind_addr, port))
        .map_err(|e| format!("bind mobile listener on {bind_addr}:{port}: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("read mobile listener addr: {e}"))?
        .port();
    state.set_port(bound);

    thread::Builder::new()
        .name("linger-mobile-accept".into())
        .spawn(move || accept_loop(listener, state, host))
        .map_err(|e| format!("spawn mobile accept thread: {e}"))?;

    Ok(MobileServer { port: bound })
}

fn accept_loop(listener: TcpListener, state: MobileState, host: Arc<dyn MobileHost>) {
    eprintln!(
        "[mobile] listening {}",
        listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "<unknown>".into())
    );
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let state = state.clone();
                let host = Arc::clone(&host);
                let _ = thread::Builder::new()
                    .name("linger-mobile-client".into())
                    .spawn(move || {
                        if let Err(e) = handle_client(stream, &state, &host) {
                            eprintln!("[mobile] client error: {e}");
                        }
                    });
            }
            Err(e) => eprintln!("[mobile] accept failed: {e}"),
        }
    }
}

/// 请求阶段的读超时。7802 绑在 0.0.0.0，同一 Wi-Fi 上任何设备都能连上来：连上不发数据
/// 就该被关掉，别让每连接一线程的模型被半开连接占满。SSE 建立后只写不读，超时随即撤掉。
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// 本地 TCP 传输：读一条请求 → 分发 → 普通响应直接写回；SSE 把连接交给泵帧循环。
fn handle_client(
    stream: TcpStream,
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
) -> Result<(), String> {
    handle_client_with_timeout(stream, state, host, REQUEST_READ_TIMEOUT)
}

fn handle_client_with_timeout(
    mut stream: TcpStream,
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    read_timeout: Duration,
) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(read_timeout));
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        Err(ReadError::TooLarge(len)) => {
            // 还没验 token 就到这一步：只回状态码，别把任何信息带出去。
            return write_response(
                &mut stream,
                413,
                "application/json",
                json!({ "ok": false, "error": format!("request body too large: {len} bytes") })
                    .to_string()
                    .as_bytes(),
            );
        }
        Err(ReadError::Io(e)) => return Err(e),
    };
    match dispatch(state, host, &request, Transport::Local) {
        Dispatch::Response(response) => write_response(
            &mut stream,
            response.status,
            response.content_type,
            &response.body,
        ),
        Dispatch::Sse { client_id, view, epoch } => {
            let _ = stream.set_read_timeout(None);
            handle_sse(stream, state, host, &client_id, view, epoch)
        }
    }
}

// ---------------------------------------------------------------------------
// 请求分发：与传输无关
// ---------------------------------------------------------------------------

/// 请求从哪条传输进来。本地 TCP（7802）与远程中继（`relay.rs`）共用同一个分发器，
/// 只有个别路由按传输区分：配对页只给本地——它会把局域网地址连 token 一起吐出来，
/// 没必要上公网。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Transport {
    Local,
    Relay,
    RelayEncrypted,
}

#[derive(Clone)]
pub(crate) struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

pub(crate) enum Dispatch {
    Response(Response),
    /// `/api/events`：调用方接管连接，按自己的传输方式跑 [`run_sse_session`]。
    Sse {
        client_id: String,
        view: Option<String>,
        epoch: u64,
    },
}

fn json_response(status: u16, body: &Value) -> Dispatch {
    Dispatch::Response(Response {
        status,
        content_type: "application/json",
        // serde_json 对 Value 序列化不会失败；万一失败也只是给手机一段空 JSON。
        body: serde_json::to_vec(body).unwrap_or_default(),
    })
}

fn asset_response(content_type: &'static str, bytes: &[u8]) -> Dispatch {
    Dispatch::Response(Response {
        status: 200,
        content_type,
        body: bytes.to_vec(),
    })
}

// Shared by legacy synchronous callers and the short-request receipt protocol.
fn unknown_delivery_error(error:&str)->bool{
    crate::platforms::chatgpt_native::delivery_unknown(error)||error.contains("尚未确认发送结果")||error.contains("尚未确认结果")
}
fn queue_phone_reply(
    state: &MobileState, host: &Arc<dyn MobileHost>, session_id: &str,
    text: &str, images: &[Value], delivery_id: &str, generation: u64, lifecycle: u64,
) -> Dispatch {
    match state.enqueue_outbox_at_revision(session_id, text, images, Some(delivery_id), generation, lifecycle) {
        Ok((id, position, ts)) => {
            // Close the race where a wait arrives between the failed attempt
            // and enqueue. An older head must retain ownership of its place.
            if position == 1 && state.flush_outbox(session_id, host.as_ref()) {
                return json_response(200, &json!({ "ok": true }));
            }
            crate::bridge::request_state_push();
            json_response(200, &json!({ "ok": true, "queued": true, "id": id, "position": position, "outboxTs": ts }))
        }
        Err(e) => json_response(if e.starts_with("outbox_persist_failed:"){500}else{429}, &json!({ "ok": false, "error": e })),
    }
}
fn deliver_phone_reply(
    state: &MobileState, host: &Arc<dyn MobileHost>, session_id: &str,
    text: &str, images: &[Value], queue_ok: bool, delivery_id:Option<&str>,
) -> Dispatch {
    deliver_phone_reply_at_generation(state, host, session_id, text, images, queue_ok, delivery_id,
        host.recycle_generation(session_id), host.chatgpt_lifecycle_revision(session_id))
}

fn deliver_phone_reply_at_generation(
    state: &MobileState, host: &Arc<dyn MobileHost>, session_id: &str,
    text: &str, images: &[Value], queue_ok: bool, delivery_id: Option<&str>, generation: u64, lifecycle: u64,
) -> Dispatch {
    if let Err(error) = host.guard_visible_session(session_id) {
        return json_response(404, &json!({"ok":false,"error":error}));
    }
    if host.recycle_generation(session_id) != generation {
        return json_response(409, &json!({"ok":false,"deliveryCancelled":true,"error":"原会话已经移入回收站"}));
    }
    if let Err(error) = state.prune_recycled_outbox(session_id, generation) {
        return json_response(500, &json!({"ok":false,"error":error}));
    }
    // Refuse unbound Grok Bot sessions (no botAgentId) before outbox
    // queueing. Unknown non-bot ids may still queue (same as desktop outbox).
    // Bound Bot send already refuses inside grok_bot::submit; this catches
    // the mobile path early with a clear 400 for the phone UI.
    if host.reply_target_unbound(session_id) {
        return json_response(400, &json!({
            "ok": false, "error": "unbound grok-bot session: missing botAgentId"
        }));
    }
    // 与桌面按下发送完全同一段：resolve 队首等待 → 落 user 消息 → 推帧。
    // 没有等待（agent 正在回复）时不再拒绝：排进该会话的 outbox，下一条等待到达
    // 自动投出。`queue:false` 保留旧语义（只在有等待时发）。
    let legacy_id=crate::store::gen_id("phone-delivery-");
    let delivery_id=delivery_id.unwrap_or(&legacy_id);
    if state.retired_delivery(session_id,delivery_id).is_some_and(|status|matches!(status.as_str(),"cancelled"|"superseded")){
        return json_response(409,&json!({"ok":false,"deliveryCancelled":true,"requestId":delivery_id,"error":"原投递已移除或被编辑替代，未重新发送"}));
    }
    if let Some(item)=state.outbox_delivery(session_id,delivery_id){
        if item.delivery_id!=delivery_id || item.text!=text || item.images!=images{return json_response(409,&json!({"ok":false,"error":"投递标识已用于另一条排队消息"}));}
        if let Some(value)=host.reply_delivery_status(session_id,delivery_id){
            if value["accepted"]==true || value["deliveryUnknown"]==true || value["deliveryCancelled"]==true{
                state.observe_delivery_status(session_id,delivery_id,&value);
                return json_response(if value["pending"]==true{202}else{200},&value);
            }
        }
        if item.status!="queued"{return json_response(202,&json!({"ok":true,"pending":true,"deliveryUnknown":true,"requestId":delivery_id,"error":item.error}));}
        let delivered=state.flush_outbox(session_id,host.as_ref());
        if delivered && state.outbox_delivery(session_id,delivery_id).is_none(){return json_response(200,&json!({"ok":true,"accepted":true,"requestId":delivery_id}));}
        if let Some(value) = state.outbox_delivery_status(session_id, delivery_id) {
            return json_response(if value["pending"] == true {202} else {200}, &value);
        }
        return json_response(202, &json!({"ok":true,"pending":true,"requestId":delivery_id}));
    }
    if let Err(error) = host.guard_chatgpt_lifecycle(session_id, lifecycle) {
        return json_response(409, &json!({"ok":false,"deliveryRejected":true,"requestId":delivery_id,"error":error}));
    }
    // Match the PC queue: a newer question cannot jump a held, in-flight or
    // uncertain older intent, even when the underlying client is now idle.
    if state.outbox_len(session_id) > 0 {
        return if queue_ok {
            queue_phone_reply(state, host, session_id, text, images, delivery_id, generation, lifecycle)
        } else {
            json_response(200, &json!({ "ok": false }))
        };
    }
    match host.reply_at_revision(session_id, text, images, delivery_id, generation, lifecycle) {
        Ok(value) if value["deliveryCancelled"] == true => {
            state.observe_delivery_status(session_id, delivery_id, &value);
            json_response(409, &value)
        }
        Ok(resolved) if resolved.as_bool().unwrap_or(false) => {
            json_response(200, &json!({ "ok": true }))
        }
        Ok(_) if queue_ok => queue_phone_reply(state, host, session_id, text, images, delivery_id, generation, lifecycle),
        Ok(_) => json_response(200, &json!({ "ok": false })),
        Err(e) => {
            let unknown=unknown_delivery_error(&e);
            let queued=unknown && queue_ok && state.enqueue_outbox_at_revision(session_id,text,images,Some(delivery_id),generation,lifecycle).is_ok();
            if queued{state.observe_delivery_status(session_id,delivery_id,&json!({"deliveryUnknown":true,"error":e}));}
            json_response(500,&json!({"ok":false,"deliveryUnknown":unknown,"deliveryRejected":!unknown,"queued":queued,"requestId":delivery_id,"error":e}))
        },
    }
}

pub(crate) fn dispatch(
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    request: &Request,
    transport: Transport,
) -> Dispatch {
    dispatch_context(state,host,request,transport,None)
}

pub(crate) fn dispatch_relay(state:&MobileState,host:&Arc<dyn MobileHost>,request:&Request,generation:u64)->Dispatch {
    dispatch_context(state,host,request,Transport::Relay,Some(generation))
}
pub(crate) fn dispatch_secure(state:&MobileState,host:&Arc<dyn MobileHost>,request:&Request,generation:u64)->Dispatch {
    dispatch_context(state,host,request,Transport::RelayEncrypted,Some(generation))
}
fn attach_detail_execution(host: &dyn MobileHost, frame: &mut Value, view: Option<&str>, composer: Option<&str>) {
    let Some(session) = view.filter(|id| frame["activeSession"]["id"].as_str() == Some(*id)) else { return; };
    let Some(composer) = composer.filter(|id| !id.is_empty()) else { return; };
    match host.mirror_detail(session, composer) {
        Ok(snapshot) => { frame["execution"] = snapshot; }
        // A missing/temporarily unavailable source must not discard the reply.
        Err(error) => { frame["executionError"] = json!(error); }
    }
}

fn starts_phone_operation(request: &Request) -> bool {
    request.method == "POST"
        && request.path.starts_with("/api/")
        && !matches!(
            request.path.as_str(),
            "/api/view"
                | "/api/visibility"
                | "/api/mirror/get"
                | "/api/mirror/subscribe"
                | "/api/mirror/unsubscribe"
                | "/api/sessions/links"
                | "/api/push/receipt"
                | "/api/push/subscribe"
                | "/api/push/unsubscribe"
                | "/api/stop"
                | "/api/outbox/hold"
                | "/api/outbox/remove"
        )
}

fn dispatch_context(state:&MobileState,host:&Arc<dyn MobileHost>,request:&Request,transport:Transport,relay_generation:Option<u64>)->Dispatch {
    let _gate=state.auth_gate.lock();
    {
        let inner=state.inner.lock().expect("mobile lock");
        if inner.auth_paused { return json_response(503,&json!({"ok":false,"error":"account_transition"})); }
        if relay_generation.is_some_and(|generation|generation!=inner.relay.generation) {
            return json_response(409,&json!({"ok":false,"error":"account_changed"}));
        }
    }
    // 软停：开关一关，包括静态页在内什么都不给。
    if !state.enabled() {
        return json_response(
            403,
            &json!({ "ok": false, "error": "mobile sync disabled" }),
        );
    }

    // 静态资源不验 token：手机的 token 在 URL fragment 里（不随请求发出），
    // 页面加载后由 JS 存起来再带给 /api/*。页面本身不含任何会话数据。
    if request.method == "GET" {
        match request.path.as_str() {
            "/account-store.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("web/account-store.js")),
            "/secure-channel.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("web/secure-channel.js")),
            "/accounts.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("web/accounts.js")),
            "/format-assets/linger-format.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-format.js")),
            "/format-assets/linger-format.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-format.css")),
            "/format-assets/linger-chatgpt-mirror.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-mirror.js")),
            "/format-assets/linger-antigravity-mirror.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-antigravity-mirror.js")),
            "/format-assets/linger-antigravity-send.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-antigravity-send.js")),
            "/format-assets/linger-chatgpt-resume.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-resume.js")),
            "/format-assets/linger-chatgpt-lifecycle.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-lifecycle.js")),
            "/format-assets/linger-chatgpt-resume.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-resume.css")),
            "/format-assets/linger-chatgpt-reset.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-reset.js")),
            "/format-assets/linger-client-accounts.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-client-accounts.js")),
            "/format-assets/linger-client-accounts.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-client-accounts.css")),
            "/format-assets/linger-chatgpt-reset.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-chatgpt-reset.css")),
            "/mirror-history.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-mirror-history.js")),
            "/format-assets/linger-interactions.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-interactions.js")),
            "/format-assets/linger-interactions.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-interactions.css")),
            "/workflows.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-workflows.js")),
            "/format-assets/linger-session-list.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-list.js")),
            "/format-assets/linger-session-list.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-list.css")),
            "/workflows.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-workflows.css")),
            "/instructions.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-instructions.js")),
            "/instructions.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-instructions.css")),
            "/dev-teams.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-dev-teams.js")),
            "/automation.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-automation.css")),
            "/automation.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-automation.js")),
            "/session-autonomy.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-autonomy.js")),
            "/session-autonomy.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-autonomy.css")),
            "/session-handoff.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-handoff.js")),
            "/session-handoff.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-session-handoff.css")),
            "/autonomous.js" => return asset_response("text/javascript; charset=utf-8", include_bytes!("../../../frontend/assets/linger-autonomous.js")),
            "/autonomous.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-autonomous.css")),
            "/dev-teams.css" => return asset_response("text/css; charset=utf-8", include_bytes!("../../../frontend/assets/linger-dev-teams.css")),
            "/" | "/index.html" => {
                return asset_response("text/html; charset=utf-8", INDEX_HTML.as_bytes())
            }
            "/app.css" => return asset_response("text/css; charset=utf-8", APP_CSS.as_bytes()),
            "/app.js" => {
                return asset_response("text/javascript; charset=utf-8", APP_JS.as_bytes())
            }
            "/push.js" => {
                return asset_response("text/javascript; charset=utf-8", PUSH_JS.as_bytes())
            }
            // SW 脚本必须是 JS 类型且同源，浏览器才肯注册；作用域 `/` 盖住 start_url。
            "/sw.js" => return asset_response("text/javascript; charset=utf-8", SW_JS.as_bytes()),
            "/manifest.webmanifest" => {
                // iOS 主屏幕应用有独立存储，凭据只能从启动地址带进去。但 iOS 15.4 起 WebKit 一解析到
                // <link rel=manifest> 就抓 manifest——页面事后改成带 token 的链接已经晚了，iOS 手里
                // 是这份不带 token 的通用版；而 manifest 里固定的 start_url 又会盖掉当前页面地址。
                // 所以通用版**不写 start_url**，让 iOS 存当前页面地址（页面自己会把地址栏保持为
                // /?k=<token>，见 app.js 凭据段）；带对 token 来取的才写 start_url（query 形式，
                // Chrome 这类真读 start_url 的 UA 保得住 query、保不住 fragment）。
                let member = match query_param(&request.query, "k") {
                    Some(k) if state.token_matches(&k) => format!("\"start_url\": \"/?k={k}\","),
                    _ => String::new(),
                };
                let manifest = MANIFEST.replace("{{START_URL_MEMBER}}", &member);
                return asset_response("application/manifest+json", manifest.as_bytes());
            }
            "/artifacts.js" => return asset_response("text/javascript; charset=utf-8", ARTIFACT_JS.as_bytes()),
            "/artifacts.css" => return asset_response("text/css; charset=utf-8", ARTIFACT_CSS.as_bytes()),
            "/icon.png" => return asset_response("image/png", ICON_PNG),
            "/qrcodegen.js" => {
                return asset_response("text/javascript; charset=utf-8", QRCODEGEN_JS.as_bytes())
            }
            "/markdown-it.umd.min.js" => {
                return asset_response("text/javascript; charset=utf-8", MARKDOWN_IT_JS.as_bytes())
            }
            _ => {}
        }
    }

    // 中继在验过手机会话后才写入 relayAuth=1。局域网即使带了这个参数也仍然要 k。
    let relay_auth = matches!(transport,Transport::Relay|Transport::RelayEncrypted)
        && query_param(&request.query, "relayAuth").as_deref() == Some("1");
    let token = query_param(&request.query, "k").unwrap_or_default();
    if !relay_auth && !state.token_matches(&token) {
        return json_response(401, &json!({ "ok": false, "error": "unauthorized" }));
    }

    if request.path=="/api/connection" && request.method=="GET" { return json_response(200,&state.connection_metadata()); }
    if transport==Transport::Relay && request.path.starts_with("/api/") && state.inner.lock().expect("mobile lock").security.required {return json_response(426,&json!({"ok":false,"error":"e2ee_pairing_required"}));}
    {
        let inner=state.inner.lock().expect("mobile lock");
        if inner.account_managed && request.path.starts_with("/api/") {
            let workspace=query_param(&request.query,"workspaceId").unwrap_or_default();
            let generation=query_param(&request.query,"generation").and_then(|v|v.parse::<u64>().ok());
            if workspace.is_empty() { return json_response(409,&json!({"ok":false,"error":"workspace_required"})); }
            if workspace!=inner.workspace_id { return json_response(409,&json!({"ok":false,"error":"workspace_mismatch"})); }
            if generation!=Some(inner.auth_epoch) { return json_response(409,&json!({"ok":false,"error":"account_changed"})); }
        }
    }

    if starts_phone_operation(request) {
        if let Some(blocked) = host.activation_block() {
            return json_response(409, &json!({
                "ok": false,
                "code": blocked.code(),
                "error": blocked.message(),
                "deliveryRejected": true,
            }));
        }
    }

    if request.method == "GET" && request.path.starts_with("/api/artifacts/") {
        return match crate::artifacts::read(&request.path["/api/artifacts/".len()..]) {
            Ok(value) => json_response(200, &value),
            Err(error) => json_response(404, &json!({"error":error})),
        };
    }

    if let Some(relative) = request.path.strip_prefix("/api/chatgpt/reset-credits/") {
        return dispatch_reset_credit(state, host, request, relative, relay_generation);
    }

    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/api/client-accounts") => {
            if request.body.len() > 8192 {
                return json_response(413, &json!({"error":"请求过长"}));
            }
            let Ok(body) = serde_json::from_str::<Value>(&request.body) else {
                return json_response(400, &json!({"error":"无效的账号请求"}));
            };
            // Assisted alignment is a readback + local default preference only;
            // it never changes desktop authentication or accepts login material.
            let align = body["action"] == "alignDesktop";
            let refresh_quota = body["action"] == "refreshQuota";
            let codex = body.get("clientId").is_none() || body["clientId"] == "chatgpt";
            let scoped_action = align || refresh_quota;
            let scoped = (align && codex)
                || (refresh_quota && (codex || body["clientId"] == "antigravity"));
            let switch_action = codex
                && matches!(
                    body["action"].as_str(),
                    Some("switchPreview" | "switchAccount" | "switchStatus" | "cancelSwitch")
                )
                && body.as_object().is_some_and(|fields| {
                    fields.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "action"
                                | "clientId"
                                | "id"
                                | "revision"
                                | "operationId"
                                | "scope"
                                | "waitForIdle"
                                | "allowRestart"
                                | "syncDefaultCli"
                        )
                    })
                });
            let task_resume_policy_action = codex
                && body["action"] == "taskResumePolicy"
                && body.as_object().is_some_and(|fields| {
                    fields.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "action"
                                | "clientId"
                                | "revision"
                                | "enabled"
                                | "allowedAccountIds"
                                | "allowedWorkspaces"
                        )
                    })
                });
            // Native shared usage is read-only and is not desktop discovery.
            // No account ID, profile, login material, or registration ticket.
            let current_quota = body["action"] == "readCurrentQuota"
                && matches!(body["clientId"].as_str(), Some("grok" | "cursor"))
                && body.as_object().is_some_and(|fields| fields.keys().all(|key|
                    matches!(key.as_str(), "action" | "clientId" | "revision")));
            if (!matches!(body["action"].as_str(), Some("list" | "select" | "auto" | "reorder" | "remove"))
                && !scoped
                && !current_quota
                && !switch_action
                && !task_resume_policy_action)
                || body.get("path").is_some()
                || (scoped_action && body.as_object().is_none_or(|fields|
                    fields.keys().any(|key| !matches!(key.as_str(), "action" | "clientId" | "id" | "revision"))))
            {
                return json_response(400, &json!({"error":"请在电脑端添加客户端账号"}));
            }
            let Some(pairing) = state.reset_pairing() else {
                return json_response(409, &json!({"ok":false,"error":"手机账号或配对已变化，请重新确认"}));
            };
            // The CLI identity probe can wait on a cold adapter startup. Only
            // take the pairing lock again for the readback or registry commit.
            drop(_gate);
            match host.client_accounts(body, &|| state.lock_pairing(&pairing, relay_generation)) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/instructions") => {
            match host.instructions(&parse_body(&request.body)) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({"ok":false,"error":error})),
            }
        }
        ("GET", "/api/session-autonomy") | ("POST", "/api/session-autonomy") => {
            let body=if request.method=="GET"{json!({"action":"status"})}else{parse_body(&request.body)};
            match host.session_autonomy(&body) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &crate::session_autonomy_runtime::request_error(&body, &error)),
            }
        }
        ("GET", "/api/session-handoff") | ("POST", "/api/session-handoff") => {
            let body = if request.method == "GET" {
                json!({
                    "op": "status",
                    "sessionId": query_param(&request.query, "sessionId"),
                    "handoffId": query_param(&request.query, "handoffId"),
                })
            } else {
                parse_body(&request.body)
            };
            match host.session_handoff(&body) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({ "ok": false, "error": error })),
            }
        }
        ("GET", "/api/dev-teams") | ("POST", "/api/dev-teams") => {
            match host.dev_teams(&request.method, &parse_body(&request.body)) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({"error":error})),
            }
        }
        ("GET", "/api/workflows") | ("POST", "/api/workflows") => {
            let body = if request.method == "GET" {
                json!({"view":query_param(&request.query,"view"),"workspace":query_param(&request.query,"workspace")})
            } else {
                parse_body(&request.body)
            };
            match host.workflows(&request.method,&body) { Ok(value)=>json_response(200,&value),Err(error)=>json_response(409,&json!({"error":error})) }
        }
        ("GET", "/pair") if transport != Transport::Local => {
            json_response(404, &json!({ "ok": false, "error": "not_found" }))
        }
        ("GET", "/pair") => {
            // 桌面浏览器从 loopback 打开（带 ?k=）；页面自己在本地画二维码。
            // 远程地址没配中继时为空串，页面据此只画局域网码。
            // 配了中继时页面只画远程码，局域网码不显示。
            let mut remote = remote_app_url(state).unwrap_or_default();
            if !remote.is_empty() && state.inner.lock().expect("mobile lock").security.required {
                let inner=state.inner.lock().expect("mobile lock");
                remote=format!("{remote}/phone/#e2ee={}&device={}",inner.token,inner.workspace_id);
            }
            // 配了中继就不把局域网地址写进页面：那个地址里带着桌面 token。
            let target = if remote.is_empty() {
                app_url(state).unwrap_or_else(|| {
                    format!(
                        "http://<局域网IP>:{0}/?k={1}#k={1}",
                        state.port().unwrap_or(DEFAULT_MOBILE_PORT),
                        state.token()
                    )
                })
            } else {
                String::new()
            };
            let page = PAIR_HTML
                .replace("{{APP_URL}}", &target)
                .replace("{{REMOTE_URL}}", &remote);
            asset_response("text/html; charset=utf-8", page.as_bytes())
        }
        ("GET", "/api/state") => {
            let view = query_param(&request.query, "view");
            let outbox_view = view.clone().or_else(|| query_param(&request.query, "outboxView"));
            let known = query_param(&request.query, "knownHistoryRevision");
            let mut frame = host.view_state_json(view.as_deref(), known.as_deref());
            state.decorate_frame(host.as_ref(), &mut frame, outbox_view.as_deref());
            if query_param(&request.query, "includeMirror").as_deref() == Some("true") {
                let composer = query_param(&request.query, "composerId");
                attach_detail_execution(host.as_ref(), &mut frame, view.as_deref(), composer.as_deref());
            }
            json_response(200, &frame)
        }
        ("GET", "/api/quick-commands") => {
            let (status, body) = host.quick_commands("GET", &Value::Null);
            json_response(status, &body)
        }
        ("POST", "/api/quick-commands") => {
            let (status, body) = host.quick_commands("POST", &parse_body(&request.body));
            json_response(status, &body)
        }
        ("GET", "/api/events") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            if client.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing client" }));
            }
            Dispatch::Sse {
                client_id: client,
                view: query_param(&request.query, "view"),
                epoch: state.auth_epoch(),
            }
        }
        ("POST", "/api/busy-auto") => {
            let body = parse_body(&request.body);
            match host.update_busy_auto(&body) {
                Ok(value) => json_response(200, &json!({ "ok": true, "busyAuto": value })),
                Err(error) => json_response(400, &json!({ "ok": false, "error": error })),
            }
        }
        ("POST", "/api/chatgpt/resume") => {
            let body=parse_body(&request.body);
            let session=body["sessionId"].as_str().unwrap_or("");
            let pause=body["pauseId"].as_str().unwrap_or("");
            if session.is_empty() || pause.is_empty() || pause.len()>128 {
                return json_response(400,&json!({"ok":false,"deliveryRejected":true,"error":"缺少有效的会话或暂停标识"}));
            }
            if body["checkOnly"]!=true && state.outbox_len(session)>0 {
                return json_response(409,&json!({"ok":false,"deliveryRejected":true,"error":"会话还有待发消息，请先处理待发队列"}));
            }
            match host.resume_chatgpt_task(session,pause,body["checkOnly"].as_bool().unwrap_or(false)) {
                Ok(value)=>json_response(if value["ok"]==false{409}else{200},&value),
                Err(error)=>json_response(409,&json!({"ok":false,"deliveryRejected":true,"error":error})),
            }
        }
        ("POST", "/api/chatgpt/task-recovery") => {
            let body = parse_body(&request.body);
            let action = body["action"].as_str().unwrap_or("");
            if !matches!(action, "status" | "checkNow" | "pause" | "resume" | "stop" | "verify" | "capabilities") {
                return json_response(400, &json!({"ok":false,"error":"无效的续跑操作"}));
            }
            if matches!(action, "checkNow" | "resume") {
                let session = body["sessionId"].as_str().unwrap_or("");
                if !session.is_empty() && state.outbox_len(session) > 0 {
                    return json_response(409, &json!({"ok":false,"error":"会话还有待发消息，请先处理待发队列"}));
                }
            }
            match host.chatgpt_task_recovery(&body) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/chatgpt/lifecycle") => {
            let body = parse_body(&request.body);
            let session = body["sessionId"].as_str().unwrap_or("");
            let action = body["action"].as_str().unwrap_or("");
            match host.chatgpt_lifecycle(session, action, body["expectedRevision"].as_u64()) {
                Ok(value) => json_response(200, &value),
                Err(error) => json_response(409, &json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/reply") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let request_id = body.get("requestId").and_then(Value::as_str);
            let retry_original = query_param(&request.query, "retryOriginal").as_deref() == Some("1");
            let text = body.get("text").and_then(Value::as_str).unwrap_or("");
            let images = match phone_reply_images(&body) {
                Ok(images) => images,
                Err(e) => {
                    return json_response(400, &json!({ "ok": false, "error": e }));
                }
            };
            if session_id.is_empty() || (text.trim().is_empty() && images.is_empty()) {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or text" }),
                );
            }
            if let Some(value) = request_id.and_then(|id| host.cancelled_reply_delivery(session_id, id)) {
                state.observe_delivery_status(session_id, request_id.expect("cancelled request has an ID"), &value);
                return json_response(409, &value);
            }
            if let Some(id) = request_id.filter(|_| !images.is_empty()) {
                // A confirmed legacy receipt can temporarily lack its image. The
                // original bytes can repair history even when the send is cached.
                if host.restore_delivery_preview(session_id, id, text, &images) {
                    let accepted = json!({"ok":true,"accepted":true,"requestId":id,"imagePreviewPending":false});
                    state.observe_delivery_status(session_id, id, &accepted);
                    return json_response(200, &accepted);
                }
            }
            if retry_original
                && !request_id.is_some_and(|id| state.can_retry_original_reply(session_id, id)
                    || matches!(state.retired_delivery(session_id, id).as_deref(), Some("reserved" | "unknown"))
                        && host.reply_delivery_status(session_id, id).is_some_and(|value| value["confirmedUnsent"] == true))
            {
                return json_response(409, &json!({
                    "ok": false, "deliveryUnknown": true, "error": "请核对原提交的回执",
                }));
            }
            let queue_ok = body.get("queue").and_then(Value::as_bool).unwrap_or(true);
            if let Some(request_id) = request_id {
                let worker_state = state.clone();
                let worker_host = Arc::clone(host);
                let worker_session = session_id.to_owned();
                let worker_text = text.to_owned();
                let worker_delivery = request_id.to_owned();
                let epoch=state.auth_epoch();
                let generation=host.recycle_generation(session_id);
                let lifecycle = body["expectedLifecycleRevision"].as_u64()
                    .unwrap_or_else(|| if retry_original { 0 } else { host.chatgpt_lifecycle_revision(session_id) });
                let reservation_body=body.clone();
                return state.receipts().start(request_id, &body, move || {
                    let _gate=worker_state.auth_gate.lock();
                    if !worker_state.auth_live(epoch) { return json_response(409,&json!({"ok":false,"error":"account_changed","deliveryCancelled":true})); }
                    match worker_state.reserve_delivery(&worker_session,&worker_delivery,&reservation_body){
                        Ok(Some(status)) if status=="accepted"=>return json_response(200,&json!({"ok":true,"accepted":true,"requestId":worker_delivery})),
                        Ok(Some(status)) if matches!(status.as_str(),"cancelled"|"superseded"|"rejected")=>return json_response(409,&json!({"ok":false,"deliveryCancelled":true,"requestId":worker_delivery,"error":"原投递已结束，未重新发送"})),
                        Ok(Some(status)) if matches!(status.as_str(),"reserved"|"unknown")=>{
                            let Some(mut value)=worker_host.reply_delivery_status(&worker_session,&worker_delivery) else {
                                return json_response(202,&json!({"ok":true,"pending":true,"deliveryUnknown":true,"requestId":worker_delivery}));
                            };
                            if value["confirmedUnsent"] != true {
                                if value["imagePreviewPending"]==true && !images.is_empty()
                                    && worker_host.restore_delivery_preview(&worker_session,&worker_delivery,&worker_text,&images) {
                                    value["imagePreviewPending"]=json!(false);
                                }
                                worker_state.observe_delivery_status(&worker_session,&worker_delivery,&value);
                                return json_response(if value["pending"]==true{202}else{200},&value);
                            }
                        },
                        Err(error)=>return json_response(500,&json!({"ok":false,"error":error})),
                        _=>{},
                    }
                    let response=deliver_phone_reply_at_generation(&worker_state, &worker_host, &worker_session,
                        &worker_text, &images, queue_ok, Some(&worker_delivery), generation, lifecycle);
                    if !worker_state.record_delivery_result(&worker_session,&worker_delivery,&response){return json_response(500,&json!({"ok":false,"deliveryUnknown":true,"error":"投递结果尚未持久化，请核对原请求","requestId":worker_delivery}));}
                    response
                });
            }
            deliver_phone_reply(state, host, session_id, text, &images, queue_ok, None)
        }
        ("GET", "/api/reply-status") => {
            let request_id = query_param(&request.query, "requestId").unwrap_or_default();
            let session_id = query_param(&request.query, "sessionId").unwrap_or_default();
            let receipts = state.receipts();
            // The durable 'sending' reservation is ambiguous after a restart,
            // but a live worker still owns this request. Keep polling it rather
            // than reporting an unknown delivery in the middle of a real send.
            if let Some(pending) = receipts.poll_pending(&request_id, &session_id) {
                return pending;
            }
            let delivery_status=host.reply_delivery_status(&session_id,&request_id);
            // Acceptance/uncertainty wins immediately. A previous rejection
            // cannot override a live queue, explicit removal or edited intent.
            if let Some(value)=delivery_status.as_ref().filter(|value|value["deliveryRejected"]!=true){state.observe_delivery_status(&session_id,&request_id,value);return json_response(if value["pending"]==true{202}else{200},value);}
            if let Some(status)=state.retired_delivery(&session_id,&request_id){
                if matches!(status.as_str(),"unknown"|"reserved") {
                    if let Some(value)=delivery_status.as_ref().filter(|value|value["confirmedUnsent"]==true) {
                        return json_response(200,value);
                    }
                    return json_response(202,&json!({"ok":true,"pending":true,"deliveryUnknown":true,"requestId":request_id}));
                }
                if status=="queued" {
                    if let Some(value)=state.outbox_delivery_status(&session_id,&request_id){return json_response(if value["pending"]==true{202}else{200},&value);}
                    return json_response(202,&json!({"ok":true,"pending":true,"deliveryUnknown":true,"requestId":request_id}));
                }
                if status=="rejected" {
                    // The durable status is only a summary; preserve the actual
                    // worker failure instead of reporting an unrelated removal.
                    if let Some(response)=receipts.poll_completed(&request_id,&session_id){return response;}
                    if let Some(value)=delivery_status.as_ref(){return json_response(200,value);}
                    return json_response(200,&json!({"ok":false,"deliveryRejected":true,"requestId":request_id,"error":"原消息发送失败，内容已保留，请重新发送"}));
                }
                return json_response(200,&json!({"ok":status=="accepted","accepted":status=="accepted","deliveryCancelled":status!="accepted","requestId":request_id,"error":if status=="accepted"{""}else{"原投递已移除或被编辑替代，未重新发送"}}));
            }
            if let Some(value)=state.outbox_delivery_status(&session_id,&request_id){
                return json_response(if value["pending"]==true{202}else{200},&value);
            }
            if let Some(value)=delivery_status.as_ref(){return json_response(200,value);}
            receipts.poll(&request_id, &session_id, state.can_retry_original_reply(&session_id, &request_id))
        }
        ("GET", "/api/clients") => json_response(200, &json!({ "clients": host.clients() })),
        ("GET", "/api/compose/workspace-availability") => {
            let Some(pairing) = state.reset_pairing() else {
                return json_response(409, &json!({"ok":false,"error":"account_changed"}));
            };
            // Directory checks can reach a mounted volume. Release the phone's
            // authorization lock while reading and recheck before returning.
            drop(_gate);
            let unavailable = host.unavailable_compose_workspaces();
            let Ok(_gate) = state.lock_pairing(&pairing, relay_generation) else {
                return json_response(409, &json!({"ok":false,"error":"account_changed"}));
            };
            json_response(200, &json!({"ok":true,"unavailableWorkspaces":unavailable}))
        }
        ("GET", "/api/models") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            json_response(200, &host.models(&client))
        }
        ("GET", "/api/grok/models") => json_response(200, &host.grok_models()),
        ("POST", "/api/cursor/group-session") => {
            let body = parse_body(&request.body);
            let workspace = body
                .get("workspace")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if workspace.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "缺少工作区路径" }));
            }
            let client_id = body
                .get("clientId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let preferred = if client_id.is_empty() {
                None
            } else {
                Some(client_id.as_str())
            };
            match host.create_cursor_group_session(&workspace, preferred) {
                Ok(result) => json_response(200, &result),
                Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/compose") => {
            let body = parse_body(&request.body);
            let compose = match ComposeRequest::from_body(&body) {
                Ok(compose) => compose,
                Err(e) => return json_response(400, &json!({ "ok": false, "error": e })),
            };
            match host.compose(&compose) {
                Ok(result) => json_response(200, &result),
                Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
            }
        }
        ("GET", "/api/grok-bot/status") => json_response(200, &host.grok_bot_status()),
        ("GET", "/api/grok-bot/agents") => json_response(200, &host.grok_bot_agents()),
        ("POST", "/api/grok-bot/create") => {
            let body = parse_body(&request.body);
            let agent_id = body
                .get("agentId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if agent_id.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing agentId" }));
            }
            let agent_name = body
                .get("agentName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match host.create_grok_bot_session(&agent_id, agent_name.as_deref()) {
                Ok(v) => json_response(200, &v),
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/grok/create") => {
            let body = parse_body(&request.body);
            let cwd = body
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| body.get("workspace").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            if cwd.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "缺少工作区路径" }));
            }
            let mode = body
                .get("mode")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|mode| !mode.is_empty())
                .map(str::to_string);
            let model = body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let effort = body
                .get("effort")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            match host.create_grok_cli_session(&cwd, &model) {
                Ok(mut created) => {
                    apply_grok_compose_prefs(
                        host.as_ref(),
                        &mut created,
                        mode.as_deref(),
                        &model,
                        &effort,
                        None,
                    );
                    json_response(200, &created)
                }
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/claude/create" | "/api/kiro/create" | "/api/kiro-ide/create") => {
            let body = parse_body(&request.body);
            let cwd = body
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| body.get("workspace").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            if cwd.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "缺少工作区路径" }));
            }
            let created = match request.path.as_str() {
                "/api/kiro/create" => host.create_kiro_session(&cwd, body["model"].as_str().unwrap_or("").trim(), body["effort"].as_str().unwrap_or("").trim()),
                "/api/kiro-ide/create" => host.create_kiro_ide_session(&cwd),
                _ => host.create_claude_session(&cwd),
            };
            match created {
                Ok(mut created) => {
                    if request.path == "/api/claude/create" {
                        apply_grok_compose_prefs(host.as_ref(), &mut created,
                            body["mode"].as_str().filter(|s| !s.trim().is_empty()),
                            body["model"].as_str().unwrap_or("").trim(),
                            body["effort"].as_str().unwrap_or("").trim(), body.get("modelParams"));
                    }
                    json_response(200, &created)
                },
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("GET", "/api/claude/models") => json_response(200, &host.claude_models()),
        ("GET", "/api/chatgpt/environment") | ("GET" | "POST", "/api/chatgpt/repair") |
        ("GET", "/api/antigravity/environment") | ("GET" | "POST", "/api/antigravity/repair") => {
            desktop_repair::dispatch(state, host, request, relay_generation, _gate)
        }
        ("GET" | "POST", "/api/antigravity/quota-refresh") => {
            desktop_repair::dispatch_quota(state, host, request, relay_generation, _gate)
        }
        ("GET", "/api/antigravity/models") => json_response(200, &host.antigravity_models()),
        ("GET", "/api/kiro/models") => json_response(200, &host.kiro_models()),
        ("GET", "/api/antigravity/summaries") => json_response(200, &host.antigravity_summaries()),
                ("POST", "/api/antigravity/create") => {
                    let body = parse_body(&request.body);
                    let cwd = body
                        .get("cwd")
                        .and_then(Value::as_str)
                        .or_else(|| body.get("workspace").and_then(Value::as_str))
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if cwd.is_empty() {
                        return json_response(400, &json!({ "ok": false, "error": "缺少工作区路径" }));
                    }
                    let model = body.get("model").and_then(Value::as_str);
                    match host.create_antigravity_session(&cwd, model) {
                        Ok(created) => json_response(200, &created),
                        Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
                    }
                },
        ("GET", "/api/chatgpt/threads") => json_response(200, &host.chatgpt_threads()),
        ("GET", "/api/chatgpt/models") => {
            let Some(pairing) = state.reset_pairing() else {
                return json_response(409, &json!({"ok":false,"error":"account_changed"}));
            };
            // A background model read can take seconds. Keep the pairing check
            // around admission and readback so it never blocks a create request.
            drop(_gate);
            let result = host.chatgpt_models_with_transport(query_param(&request.query, "transport").as_deref());
            let Ok(_gate) = state.lock_pairing(&pairing, relay_generation) else {
                return json_response(409, &json!({"ok":false,"error":"account_changed"}));
            };
            match result {
                Ok(models) => json_response(200, &models),
                Err(error) => json_response(500, &json!({ "ok": false, "error": error })),
            }
        }
        ("POST", "/api/chatgpt/create") => {
            let body = parse_body(&request.body);
            let cwd = body
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| body.get("workspace").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            if cwd.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "缺少工作区路径" }));
            }
            let model = body.get("model").and_then(Value::as_str).unwrap_or("").trim();
            let effort = body.get("effort").and_then(Value::as_str).unwrap_or("").trim();
            let transport = body.get("transport").and_then(Value::as_str);
            if body.get("transport").is_some_and(|v| !v.is_string()) || crate::platforms::chatgpt_native::transport(transport).is_err() {
                return json_response(400, &json!({"ok":false,"error":"无效的 ChatGPT 通道"}));
            }
            match host.create_chatgpt_session_with_transport(&cwd, model, effort, body.get("modelParams"), transport) {
                Ok(created) => {
                    if body["prepareFirstReply"] == true && created["transport"] == "silent" {
                        if let Some(session_id) = created["sessionId"].as_str() {
                            host.warm_chatgpt_first_reply(session_id);
                        }
                    }
                    json_response(200, &created)
                },
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/grok-bot/delete-group") => {
            // Same batch trash as desktop linger_delete_grok_bot_agent_group:
            // one op_delete_sessions + wait clears (not N× sessions.json rewrite).
            let body = parse_body(&request.body);
            let agent_id = body
                .get("agentId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let unbound = body
                .get("unbound")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if agent_id.is_empty() && !unbound {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing agentId or unbound" }),
                );
            }
            match host.delete_grok_bot_agent_group(&agent_id, unbound, state, body["skipProtected"] == true) {
                Ok(v) => {
                    eprintln!(
                        "[mobile] delete-group agent={agent_id} unbound={unbound} deleted={}",
                        v.get("deleted").and_then(Value::as_u64).unwrap_or(0)
                    );
                    json_response(200, &v)
                }
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("GET", "/api/session-model") => {
            let session_id = query_param(&request.query, "sessionId").unwrap_or_default();
            if session_id.trim().is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing sessionId" }));
            }
            match host.session_model(session_id.trim()) {
                Ok(result) => json_response(200, &result),
                Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/session-model") => {
            let body = parse_body(&request.body);
            let session_id = body
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if session_id.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing sessionId" }));
            }
            let model = body.get("model").and_then(Value::as_str).unwrap_or("");
            let effort = body.get("effort").and_then(Value::as_str).unwrap_or("");
            let max_mode = body
                .get("maxMode")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match host.set_session_model(
                session_id,
                model,
                effort,
                max_mode,
                body.get("modelParams"),
            ) {
                Ok(result) => json_response(200, &result),
                Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/mode") => {
            let body = parse_body(&request.body);
            let session_id = body
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let mode_raw = body
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if session_id.is_empty() || mode_raw.is_empty() {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or mode" }),
                );
            }
            let mode = if host.keeps_raw_mode(session_id) {
                mode_raw.to_string()
            } else {
                crate::autochat::normalize_composer_mode(Some(mode_raw))
            };
            match host.set_mode(session_id, &mode) {
                Ok(result) => json_response(200, &result),
                Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/decision") => {
            let body = parse_body(&request.body);
            let field = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("").trim();
            let (session, request_id, kind, action) = (field("sessionId"), field("bubbleId"), field("kind"), field("action"));
            if session.is_empty() || request_id.is_empty() || kind.is_empty() || !matches!(action, "accept" | "reject" | "reconcile") {
                return json_response(400, &json!({"ok":false,"error":"missing or invalid decision fields"}));
            }
            match host.resolve_decision(session, request_id, kind, action, body.get("answers")) {
                Ok(result) => json_response(200, &result),
                Err(error) => json_response(409, &json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/stop") => {
            let body = parse_body(&request.body);
            // 有 `sessionIds`（含空数组）走批量；否则保持单条 `sessionId`（空仍 400）。
            if body.get("sessionIds").is_some() {
                let mut seen = BTreeSet::new();
                let ids: Vec<String> = body
                    .get("sessionIds")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
                    .map(str::to_string)
                    .collect();
                match host.stop_many(&ids, body["antigravityStopTargets"].as_object()) {
                    Ok(result) => json_response(200, &result),
                    Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
                }
            } else {
                let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
                if session_id.is_empty() {
                    return json_response(
                        400,
                        &json!({ "ok": false, "error": "missing sessionId" }),
                    );
                }
                match host.stop(session_id, body["antigravityStopTarget"].as_str()) {
                    Ok(result) => json_response(200, &result),
                    Err(e) => json_response(502, &json!({ "ok": false, "error": e })),
                }
            }
        }
        ("POST", "/api/outbox/retry") => {
            let body=parse_body(&request.body);
            let session=body["sessionId"].as_str().unwrap_or("");let id=body["id"].as_str().unwrap_or("");
            let delivery=body["deliveryId"].as_str().unwrap_or("");
            if session.is_empty() || id.is_empty() || delivery.is_empty() || body["confirmedUnsent"]!=true{
                return json_response(400,&json!({"ok":false,"error":"请先核对原会话，并明确确认这条消息未发送"}));
            }
            if state.receipts().poll_pending(delivery,session).is_some(){
                return json_response(409,&json!({"ok":false,"pending":true,"deliveryUnknown":true,"error":"原消息仍在投递，请稍后核对"}));
            }
            if let Some(value)=host.reply_delivery_status(session,delivery){
                if value["accepted"]==true && value["ok"]==true{
                    state.observe_delivery_status(session,delivery,&value);
                    return json_response(200,&value);
                }
            }
            let revision = host.chatgpt_lifecycle_revision(session);
            if let Err(error) = host.guard_chatgpt_lifecycle(session, revision) {
                return json_response(409, &json!({"ok":false,"error":error,"deliveryUnknown":true}));
            }
            match state.retry_unknown_outbox_checked(session,id,delivery,revision){
                Ok(replacement)=>{
                    crate::bridge::request_state_push();
                    crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
                    json_response(200,&json!({"ok":true,"queued":true,"id":id,"requestId":replacement,"deliveryId":replacement,"replacesRequestId":delivery,"position":1}))
                },
                Err(error)=>json_response(if error.starts_with("outbox_persist_failed:"){500}else{409},&json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/outbox/lifecycle") => {
            let body = parse_body(&request.body);
            let session = body["sessionId"].as_str().unwrap_or("");
            let id = body["id"].as_str().unwrap_or("");
            let delivery = body["deliveryId"].as_str().unwrap_or("");
            if let Err(error) = host.guard_visible_session(session) {
                return json_response(404, &json!({"ok":false,"error":error}));
            }
            let revision = host.chatgpt_lifecycle_revision(session);
            let Some(item) = state.outbox_delivery(session, id).filter(|row|
                row.id == id && row.delivery_id == delivery && row.status == "queued" && row.lifecycle_revision != revision)
            else {
                return json_response(409, &json!({"ok":false,"error":"待发内容状态已更新，请刷新"}));
            };
            if let Some(value) = host.reply_delivery_status(session, delivery).filter(|value| value["accepted"] == true || value["deliveryUnknown"] == true) {
                state.observe_delivery_status(session, delivery, &value);
                return json_response(409, &json!({"ok":false,"error":"原投递状态已更新，请先核对"}));
            }
            if body["action"] == "draft" {
                return json_response(200, &json!({"ok":true,"text":item.text,"images":item.images}));
            }
            if body["action"] != "resume" {
                return json_response(400, &json!({"ok":false,"error":"不支持此待发操作"}));
            }
            if let Err(error) = host.guard_chatgpt_lifecycle(session, revision)
                .and_then(|()| state.resume_lifecycle_outbox(session, &item, revision)) {
                return json_response(409, &json!({"ok":false,"error":error}));
            }
            crate::bridge::request_state_push();
            crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
            json_response(200, &json!({"ok":true}))
        }
        ("POST", "/api/outbox/remove") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            if session_id.is_empty() || id.is_empty() {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or id" }),
                );
            }
            let removed = match state.remove_outbox_checked(session_id, id){Ok(value)=>value,Err(error)=>return json_response(500,&json!({"ok":false,"error":error}))};
            if removed {
                crate::bridge::request_state_push();
            }
            json_response(200, &json!({ "ok": true, "removed": removed }))
        }
        ("POST", "/api/outbox/hold") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            if session_id.is_empty() || id.is_empty() {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or id" }),
                );
            }
            if let Some(item)=state.outbox_delivery(session_id,id){if let Some(value)=host.reply_delivery_status(session_id,&item.delivery_id){state.observe_delivery_status(session_id,&item.delivery_id,&value);}}
            let holding = match state.hold_outbox_checked(session_id, id){Ok(value)=>value,Err(error)=>return json_response(if error.starts_with("delivery_unknown:"){409}else{500},&json!({"ok":false,"error":error}))};
            json_response(200, &json!({ "ok": true, "holding": holding }))
        }
        ("POST", "/api/outbox/release") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            if session_id.is_empty() || id.is_empty() {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or id" }),
                );
            }
            if let Err(error)=state.release_outbox_checked(session_id,id){return json_response(500,&json!({"ok":false,"error":error}));}
            json_response(200, &json!({ "ok": true }))
        }
        ("POST", "/api/outbox/update") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            let id = body.get("id").and_then(Value::as_str).unwrap_or("");
            let text = body.get("text").and_then(Value::as_str).unwrap_or("");
            if session_id.is_empty() || id.is_empty() {
                return json_response(
                    400,
                    &json!({ "ok": false, "error": "missing sessionId or id" }),
                );
            }
            if let Some(item)=state.outbox_delivery(session_id,id){if let Some(value)=host.reply_delivery_status(session_id,&item.delivery_id){state.observe_delivery_status(session_id,&item.delivery_id,&value);}}
            match state.update_outbox(session_id, id, text) {
                Ok(updated) => {
                    let delivered = updated
                        && body.get("flush").and_then(Value::as_bool).unwrap_or(false)
                        && state.flush_outbox(session_id, host.as_ref());
                    if updated {
                        crate::bridge::request_state_push();
                    }
                    json_response(
                        200,
                        &json!({ "ok": true, "updated": updated, "delivered": delivered }),
                    )
                }
                Err(e) if e=="这条消息正在发送，请稍后再试"=>json_response(200,&json!({"ok":true,"updated":false,"delivered":false})),
                Err(e) => json_response(if e.starts_with("outbox_persist_failed:"){500}else if e.starts_with("delivery_unknown:"){409}else{400}, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/outbox/flush") => {
            let body = parse_body(&request.body);
            let session_id = body.get("sessionId").and_then(Value::as_str).unwrap_or("");
            if session_id.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing sessionId" }));
            }
            let delivered = state.flush_outbox(session_id, host.as_ref());
            if delivered {
                crate::bridge::request_state_push();
            }
            json_response(200, &json!({ "ok": true, "delivered": delivered }))
        }
        ("GET", "/api/sessions/trash") => json_response(200, &json!({"ok":true,"sessions":host.list_recycled_sessions()})),
        ("POST", "/api/sessions/restore") => {
            let body = parse_body(&request.body);
            let Some(id) = body["sessionId"].as_str().map(str::trim).filter(|id| !id.is_empty()) else {
                return json_response(400, &json!({"ok":false,"error":"missing sessionId"}));
            };
            match host.restore_recycled_session(id) {
                Ok(true) => {
                    crate::bridge::request_state_push();
                    json_response(200, &json!({"ok":true,"restored":true}))
                }
                Ok(false) => json_response(200, &json!({"ok":true,"restored":false})),
                Err(error) => json_response(500, &json!({"ok":false,"error":error})),
            }
        }
        ("POST", "/api/sessions/links") => {
            let body = parse_body(&request.body);
            let ids: BTreeSet<_> = body["ids"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            json_response(200, &host.session_link_states(&ids))
        }
        ("POST", "/api/sessions/delete") => {
            // 单删与批量同一个口：`sessionIds` 一个或多个。去空、去重、保序；一次最多也就是
            // 列表里那几十条，不另设上限（body 本身有 MAX_BODY_BYTES）。
            let body = parse_body(&request.body);
            let mut seen = BTreeSet::new();
            let ids: Vec<String> = body
                .get("sessionIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
                .map(str::to_string)
                .collect();
            if ids.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing sessionIds" }));
            }
            match host.delete_sessions(&ids, state, body["skipProtected"] == true) {
                Ok(result) => {
                    let blocked = result.blocked.iter().map(|block| &block.session_id).collect::<BTreeSet<_>>().len();
                    json_response(
                        200,
                        &json!({
                            "ok": true,
                            "deleted": result.deleted_ids.len(),
                            "missing": if blocked == 0 { ids.len() - result.deleted_ids.len() } else { 0 },
                            "deletedIds": result.deleted_ids,
                            "blocked": result.blocked,
                            "cleanupWarning": result.cleanup_warning,
                        }),
                    )
                }
                Err(e) => json_response(500, &json!({ "ok": false, "error": e })),
            }
        }
        ("GET", "/api/push/key") => match state.push_public_key() {
            Some(public_key) => json_response(200, &json!({ "ok": true, "publicKey": public_key })),
            None => json_response(503, &json!({ "ok": false, "error": "push key not ready" })),
        },
        ("POST", "/api/push/receipt") => {
            let body=parse_body(&request.body);
            let client=query_param(&request.query,"client").unwrap_or_default();
            let target=body["targetKey"].as_str().unwrap_or_default();
            let owned = state.autonomy_push_targets().into_iter().any(|(identity, sub)| {
                identity.binding_key == target && sub.client == client
                    && body["bindingGeneration"].as_str() == Some(sub.binding_generation.as_str())
                    && body["userId"].as_str() == Some(sub.user_id.as_str())
                    && body["workspaceId"].as_str() == Some(sub.workspace_id.as_str())
            });
            if !owned {return json_response(409,&json!({"error":"notification_binding_changed"}));}
            match host.session_autonomy(&json!({"action":"notice_displayed","noticeId":body["noticeId"],"targetKey":target})) {
                Ok(value)=>json_response(200,&value),Err(error)=>json_response(409,&json!({"error":error}))
            }
        },
        ("POST", "/api/push/subscribe") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            match state.push_subscribe(&client, &parse_body(&request.body)) {
                Ok(count) => json_response(200, &json!({ "ok": true, "count": count })),
                Err(e) => json_response(400, &json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/api/push/unsubscribe") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            match state.push_unsubscribe_owned(&client, &parse_body(&request.body)) {
                Ok(removed) => json_response(200, &json!({ "ok": true, "removed": removed })),
                Err(error) => json_response(if error == "missing endpoint" {400} else {409}, &json!({ "ok": false, "error": error })),
            }
        }
        ("POST", "/api/push/test") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            match state.push_test(&client, PUSH_TEST_DELAY) {
                Ok(()) => json_response(
                    200,
                    &json!({ "ok": true, "scheduled": true, "delayMs": PUSH_TEST_DELAY.as_millis() as u64 }),
                ),
                Err(e) => json_response(404, &json!({ "ok": false, "error": e })),
            }
        }
        // 免打扰：手机切开关时同步过来，桌面据此不给这台手机推。手机是权威（localStorage），
        // 页面内的静音不经这里。
        ("POST", "/api/push/mute") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            let Some(muted) = parse_body(&request.body)
                .get("muted")
                .and_then(Value::as_bool)
            else {
                return json_response(400, &json!({ "ok": false, "error": "missing muted" }));
            };
            let changed = state.push_set_muted(&client, muted);
            json_response(
                200,
                &json!({ "ok": true, "muted": muted, "changed": changed }),
            )
        }
        ("POST", "/api/view") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            let body = parse_body(&request.body);
            let view = body
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string);
            // 页面顺带报可见性：切后台/锁屏 = hidden:true，此后「回来了」才推系统通知。
            if let Some(hidden) = body.get("hidden").and_then(Value::as_bool) {
                state.set_client_hidden(&client, hidden);
            }
            // 进会话时前端要立刻画历史：HTTP 带回这一帧，不再经 SSE 再推一份（同一份
            // 大 JSON 走两遍，Wi-Fi 上更慢）。可见性 / 回列表不带 includeFrame，行为照旧。
            let include_frame = body
                .get("includeFrame")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subscriber = state.set_view(&client, view.clone());
            // HTTP history reads must also work while EventSource is reconnecting.
            // Authentication above already protects the snapshot; a live SSE
            // subscriber is only needed when delivering the frame over SSE.
            if include_frame {
                if body["preferRecent"] == true {
                    if let Some(recent) = view.as_deref().and_then(|id| host.recent_history(id, body["historyFirst"] == true)) {
                        return json_response(200, &json!({ "ok": true, "recentSession": recent }));
                    }
                }
                let mut payload = host.view_state_json(view.as_deref(), body["knownHistoryRevision"].as_str());
                state.decorate_frame(host.as_ref(), &mut payload, view.as_deref());
                if body["includeMirror"] == true {
                    attach_detail_execution(host.as_ref(), &mut payload, view.as_deref(), body["composerId"].as_str());
                }
                return json_response(200, &json!({ "ok": true, "frame": payload }));
            }
            match subscriber {
                Some(tx) => {
                    // 打开会话不再自动对接：排队的那一句要能先改，再由手机点「对接」投进当前等待。
                    // 新等待到达时仍由 bridge 投队首；正在改队首则按住，保存后再投。
                    let mut payload = host.state_json(view.as_deref());
                    state.decorate_frame(host.as_ref(), &mut payload, view.as_deref());
                    let _ = tx.send(sse_frame("state", &payload));
                    json_response(200, &json!({ "ok": true }))
                }
                None => json_response(
                    404,
                    &json!({ "ok": false, "error": "client not connected" }),
                ),
            }
        }
        ("POST", "/api/mirror/subscribe") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            let composer = parse_body(&request.body)
                .get("composerId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if composer.is_empty() {
                return json_response(400, &json!({ "ok": false, "error": "missing composerId" }));
            }
            // 先记账再订阅：SSE 断线是按 clients 里这份账退订的，反过来写，
            // 「订阅成功、记账之前断线」就会在 runtime 里留下永远退不掉的订阅。
            if !state.add_mirror(&client, &composer) {
                return json_response(
                    404,
                    &json!({ "ok": false, "error": "client not connected" }),
                );
            }
            match host.mirror_subscribe(&mirror_tag(&client), &composer) {
                Ok(snapshot) => json_response(200, &snapshot),
                Err(e) => {
                    state.remove_mirror(&client, &composer);
                    json_response(500, &json!({ "ok": false, "error": e }))
                }
            }
        }
        ("POST", "/api/mirror/unsubscribe") => {
            let client = query_param(&request.query, "client").unwrap_or_default();
            let composer = parse_body(&request.body)
                .get("composerId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            state.remove_mirror(&client, &composer);
            host.mirror_unsubscribe(&mirror_tag(&client), &composer);
            json_response(200, &json!({ "ok": true }))
        }
        ("GET", "/api/mirror/get") => {
            let composer = query_param(&request.query, "composerId").unwrap_or_default();
            json_response(200, &host.mirror_snapshot(&composer))
        }
        ("POST", "/api/mirror/archive") => {
            let body = parse_body(&request.body);
            let session = body["composerId"].as_str().unwrap_or("");
            if session.is_empty() { return json_response(400, &json!({"ok":false,"error":"missing composerId"})); }
            match host.mirror_archive(session,&body) {
                Ok(page) => json_response(200,&page),
                Err(error) => json_response(400,&json!({"ok":false,"error":error})),
            }
        }
        _ => json_response(404, &json!({ "ok": false, "error": "not_found" })),
    }
}

fn dispatch_reset_credit(
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    request: &Request,
    route: &str,
    relay_generation: Option<u64>,
) -> Dispatch {
    let invalid = || json_response(400, &json!({"ok":false,"error":"无效的重置卡请求"}));
    let payload = match (request.method.as_str(), route) {
        ("GET", "requests") => chatgpt_reset::Request::Status { request_id: None },
        ("GET", path) if path.starts_with("requests/") => {
            let id = &path["requests/".len()..];
            if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
                return invalid();
            }
            chatgpt_reset::Request::Status { request_id: Some(id.into()) }
        }
        ("POST", "prepare" | "consume" | "cancel" | "retry" | "refresh") => {
            if request.body.len() > 4096 { return invalid(); }
            let Ok(Value::Object(mut body)) = serde_json::from_str(&request.body) else { return invalid() };
            let action = if route == "consume" { "confirm" } else { route };
            if body.insert("action".into(), json!(action)).is_some() { return invalid(); }
            let Ok(decoded) = serde_json::from_value(Value::Object(body)) else { return invalid() };
            decoded
        }
        _ => return json_response(404, &json!({"ok":false,"error":"not_found"})),
    };
    let Some(pairing) = state.reset_pairing() else {
        return json_response(409, &json!({"ok":false,"error":"手机账号已变化，请重新连接"}));
    };
    let caller = chatgpt_reset::Caller {
        pairing: Some(pairing), phone: Some(state.clone()), relay_generation,
    };
    match host.chatgpt_reset_credit(caller, payload) {
        Ok(value) => {
            let accepted = value["status"] == "queued" || value["status"] == "sending" || value["refreshing"] == true;
            json_response(if accepted { 202 } else { 200 }, &value)
        }
        Err(error) => json_response(409, &json!({"ok":false,"error":error})),
    }
}

// ---------------------------------------------------------------------------
// SSE 会话：与传输无关的泵帧循环
// ---------------------------------------------------------------------------

/// SSE 帧的出口。本地是 `TcpStream`（[`TcpSink`]），中继是 `POST /_relay/frames`。
/// 一次交付一批帧（同一时刻攒下的若干帧合成一次写/一次 HTTP 调用）；
/// 返回 false = 对端已断，会话随即收尾。
pub(crate) trait FrameSink {
    fn send(&mut self, frames: &[String]) -> bool;
}

/// 一批最多攒多少帧：防止手机长时间不读时把内存里的积压一次性塞给传输层。
const MAX_FRAME_BATCH: usize = 32;
// Leave room for JSON escaping and the encrypted envelope at the relay.
// An individually large history frame travels on its own.
const MAX_FRAME_BATCH_BYTES: usize = 8 * 1024 * 1024;
const PING_FRAME: &str = "event: ping\ndata: {}\n\n";

fn next_sse_batch(rx: &mpsc::Receiver<String>, deferred: &mut Option<String>) -> Option<Vec<String>> {
    let first = match deferred.take() {
        Some(frame) => frame,
        None => match rx.recv_timeout(PING_INTERVAL) {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Timeout) => return Some(vec![PING_FRAME.to_string()]),
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        },
    };
    let mut bytes = first.len();
    let mut batch = vec![first];
    while batch.len() < MAX_FRAME_BATCH && bytes < MAX_FRAME_BATCH_BYTES {
        let Ok(frame) = rx.try_recv() else { break };
        if frame.len() > MAX_FRAME_BATCH_BYTES - bytes {
            *deferred = Some(frame);
            break;
        }
        bytes += frame.len();
        batch.push(frame);
    }
    Some(batch)
}

/// 注册客户端 → 首帧 → 泵帧直到对端断开或被新一代顶替 → 退订镜像、注销。
/// 所有传输共用；调用方只负责在进入前把响应头（`text/event-stream`）送出去。
pub(crate) fn run_sse_session(
    sink: &mut dyn FrameSink,
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    client_id: &str,
    view: Option<String>,
) {
    run_sse_session_at(sink,state,host,client_id,view,state.auth_epoch());
}

pub(crate) fn run_sse_session_at(sink:&mut dyn FrameSink,state:&MobileState,host:&Arc<dyn MobileHost>,client_id:&str,view:Option<String>,epoch:u64) {
    let initial_guard=state.auth_gate.lock();
    if !state.auth_live(epoch) { return; }
    let (generation, rx, stale) = state.register_client(client_id, view.clone());
    // 新连接从零开始：上一代（若有）的镜像订阅逐个退掉，前端重连后会自己重订。
    // 旧连接线程晚些退出时代际对不上，不会再退一次。
    let tag = mirror_tag(client_id);
    for composer in &stale {
        host.mirror_unsubscribe(&tag, composer);
    }
    eprintln!("[mobile] sse connected client={client_id} gen={generation}");

    // 连接即推一帧，省掉「先拉快照再开流」之间那段竞态窗口。
    let mut payload = host.state_json(view.as_deref());
    state.decorate_frame(host.as_ref(), &mut payload, view.as_deref());
    let first = sse_frame("state", &payload);
    let mut alive = sink.send(&[first]);
    drop(initial_guard);

    let mut deferred = None;
    while alive {
        let Some(batch) = next_sse_batch(&rx, &mut deferred) else { break };
        let _gate=state.auth_gate.lock();
        if !state.auth_live(epoch) { break; }
        alive = sink.send(&batch);
    }

    if let Some(mirrors) = state.unregister_client(client_id, generation) {
        for composer in &mirrors {
            host.mirror_unsubscribe(&tag, composer);
        }
    }
    eprintln!("[mobile] sse disconnected client={client_id} gen={generation}");
}

struct TcpSink(TcpStream);

impl FrameSink for TcpSink {
    fn send(&mut self, frames: &[String]) -> bool {
        for frame in frames {
            if self.0.write_all(frame.as_bytes()).is_err() {
                return false;
            }
        }
        self.0.flush().is_ok()
    }
}

fn handle_sse(
    mut stream: TcpStream,
    state: &MobileState,
    host: &Arc<dyn MobileHost>,
    client_id: &str,
    view: Option<String>,
    epoch: u64,
) -> Result<(), String> {
    let headers = "HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\r\n";
    stream
        .write_all(headers.as_bytes())
        .map_err(|e| format!("sse headers: {e}"))?;
    let mut sink = TcpSink(stream);
    run_sse_session_at(&mut sink, state, host, client_id, view, epoch);
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP 底座（复制自 autochat/linger_bridge.rs；那台是生产通道，本轮不动它）
// ---------------------------------------------------------------------------

/// 一条已解析的 HTTP 请求。本地由 [`read_request`] 从 TCP 读出；中继传输由 `relay.rs`
/// 从 `/_relay/pull` 的 JSON 里拼出同样的形状——[`dispatch`] 不关心来源。
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: String,
}

/// 请求体上限。除发图以外的接口仍是 1MB：同一 Wi-Fi 上任何设备发一个巨大的
/// `Content-Length` 不能让桌面按它说的分配内存。
const MAX_BODY_BYTES: usize = 1_048_576;
/// 只放宽发图的入口：`POST /api/reply`、新建会话的 `POST /api/compose` 和带图自动执行的 `POST /api/session-autonomy`。
/// 桌面一次最多 8 张、每张 base64 12MB，再留 1MB 给正文和 JSON。
const MAX_REPLY_BODY_BYTES: usize = 8 * 12 * 1024 * 1024 + MAX_BODY_BYTES;

fn body_limit(method: &str, path: &str) -> usize {
    if method == "POST"
        && (path == "/api/reply" || path == "/api/compose" || path == "/api/session-autonomy")
    {
        MAX_REPLY_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    }
}

/// 会话建好之后再写模式和模型。失败不撤销会话，调用方看 `modeError` / `modelError`。
fn apply_grok_compose_prefs(
    host: &dyn MobileHost,
    result: &mut Value,
    mode: Option<&str>,
    model: &str,
    effort: &str,
    model_params: Option<&Value>,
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
    if let Some(mode) = mode {
        match host.set_mode(&session_id, mode) {
            Ok(applied) => {
                result["mode"] = applied.get("mode").cloned().unwrap_or_else(|| json!(mode));
            }
            Err(error) => {
                result["modeError"] = json!(error);
            }
        }
    }
    if model.is_empty() {
        return;
    }
    match host.set_session_model(&session_id, model, effort, false, model_params) {
        Ok(applied) => {
            if applied["params"].is_array() { result["params"] = applied["params"].clone(); }
            result["model"] = applied
                .get("model")
                .cloned()
                .unwrap_or_else(|| json!(model));
            result["effort"] = applied
                .get("effort")
                .cloned()
                .unwrap_or_else(|| json!(effort));
        }
        Err(error) => {
            result["modelError"] = json!(error);
        }
    }
}

enum ReadError {
    /// 传输层错误或对端关闭；调用方直接放弃这条连接。
    Io(String),
    /// `Content-Length` 超过 [`MAX_BODY_BYTES`]；调用方回 413。
    TooLarge(usize),
}

fn read_request(stream: &mut TcpStream) -> Result<Request, ReadError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream
            .read(&mut chunk)
            .map_err(|e| ReadError::Io(format!("read: {e}")))?;
        if n == 0 {
            return Err(ReadError::Io("connection closed before headers".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > MAX_BODY_BYTES {
            return Err(ReadError::Io("headers too large".into()));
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
    if content_length > body_limit(&method, &path) {
        return Err(ReadError::TooLarge(content_length));
    }

    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream
            .read(&mut chunk)
            .map_err(|e| ReadError::Io(format!("read body: {e}")))?;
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

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        _ => "OK",
    }
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let cache_control = if content_type.starts_with("text/html") {
        "no-store"
    } else {
        "no-cache"
    };
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache_control}\r\nConnection: close\r\n\r\n",
        status_text(status),
        body.len(),
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|e| format!("write: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))
}

/// 手机发图与桌面同一份限制：最多 8 张，png/jpeg/gif/webp/bmp/tiff，单张 base64 12MB。
pub(crate) fn phone_reply_images(body: &Value) -> Result<Vec<Value>, String> {
    let Some(raw) = body.get("images") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some(list) = raw.as_array() else {
        return Err("images 须是数组".into());
    };
    if list.is_empty() {
        return Ok(Vec::new());
    }
    if list.len() > 8 {
        return Err("一次最多发送 8 张图片".into());
    }
    let mut out = Vec::with_capacity(list.len());
    for image in list {
        let Some((name, mime, data)) = crate::wait::image_markdown_parts(image) else {
            return Err("图片附件缺少数据".into());
        };
        let Some(mime) = phone_image_mime(&mime) else {
            return Err(format!("只接受 png、jpeg、gif、webp、bmp、tiff（{mime}）"));
        };
        if data.len() > 12 * 1024 * 1024 {
            return Err(format!("图片「{name}」太大"));
        }
        if !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err(format!("图片「{name}」数据无效"));
        }
        out.push(json!({ "name": name, "mimeType": mime, "data": data }));
    }
    Ok(out)
}

fn phone_image_mime(mime: &str) -> Option<String> {
    let bare = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    match bare.as_str() {
        "image/png" => Some("image/png".into()),
        "image/jpeg" | "image/jpg" => Some("image/jpeg".into()),
        "image/gif" => Some("image/gif".into()),
        "image/webp" => Some("image/webp".into()),
        "image/bmp" => Some("image/bmp".into()),
        "image/tiff" | "image/x-tiff" => Some("image/tiff".into()),
        _ => None,
    }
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

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::WaitRequest;

    pub(super) struct DirectHost {
        pub store: Arc<Store>,
        pub wait: WaitState,
        /// 步 4 起给镜像用例：接一台真 `MirrorRuntime`（FakeBubbles 供数据）。
        pub mirror: Option<Arc<crate::mirror::MirrorRuntime>>,
    }

    impl MobileHost for DirectHost {
        fn client_accounts<'a>(
            &self, request: Value, authorize: &dyn Fn() -> Result<AccountAuthorization<'a>, String>,
        ) -> Result<Value, String> {
            crate::client_accounts::handle_checked(&self.store, request, false, authorize)
        }
        fn resume_chatgpt_task(&self,session:&str,pause:&str,check:bool)->Result<Value,String>{
            Ok(json!({"ok":true,"sessionId":session,"pauseId":pause,"checkOnly":check}))
        }
        fn instructions(&self, body: &Value) -> Result<Value, String> {
            crate::instructions::request(&self.store, body)
        }
        fn unavailable_compose_workspaces(&self) -> Vec<String> {
            unavailable_compose_workspaces(&self.store)
        }
        fn state_json(&self, view: Option<&str>) -> Value {
            mobile_state_json(&self.store, &self.wait, view)
        }

        fn recent_history(&self, session_id: &str, allow_complete: bool) -> Option<Value> {
            stored_recent_history(&self.store, session_id, allow_complete)
        }

        fn view_state_json(&self, view: Option<&str>, known_history: Option<&str>) -> Value {
            mobile_view_state(&self.store, &self.wait, view, known_history)
        }

        fn recycle_generation(&self, session: &str) -> u64 {
            self.store.read(|data| data.sessions.recycle_generation(session))
        }

        fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
            self.reply_with_images(session_id, text, &[])
        }

        fn reply_with_images(
            &self,
            session_id: &str,
            text: &str,
            images: &[Value],
        ) -> Result<Value, String> {
            crate::commands::resolve_and_append(
                &self.store,
                &self.wait,
                session_id,
                text.to_string(),
                images.to_vec(),
            )
        }

        fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
            let runtime = self.mirror.as_ref().ok_or("测试宿主没有镜像")?;
            // 不 start() 轮询线程：测试自己驱动 broadcast_mirror。
            Ok(runtime.subscribe(composer_id, tag))
        }

        fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
            if let Some(runtime) = &self.mirror {
                runtime.unsubscribe(composer_id, tag);
            }
        }

        fn mirror_snapshot(&self, composer_id: &str) -> Value {
            match &self.mirror {
                Some(runtime) => runtime.snapshot(composer_id),
                None => {
                    json!({ "composerId": composer_id, "order": [], "steps": [], "subscribed": false })
                }
            }
        }

        fn delete_sessions(&self, ids: &[String], state: &MobileState, skip: bool) -> Result<crate::commands::RecycledSessions, String> {
            crate::commands::recycle_sessions(&self.store, &self.wait, Some(ids), Some(state), skip)
        }

        fn list_recycled_sessions(&self) -> Value { crate::session_list::trash(&self.store) }
        fn restore_recycled_session(&self, id: &str) -> Result<bool, String> { crate::session_list::restore_exact(&self.store, id) }
        fn session_link_states(&self, ids: &BTreeSet<&str>) -> Value { crate::session_list::links(&self.store, ids) }

        fn update_busy_auto(&self, body: &Value) -> Result<Value, String> {
            crate::busy_auto::apply_phone(&self.store, &self.wait, None, body)
        }

        fn delete_grok_bot_agent_group(
            &self,
            agent_id: &str,
            unbound: bool,
            state: &MobileState,
            skip: bool,
        ) -> Result<Value, String> {
            crate::platforms::grok_bot::delete_agent_group_sessions(
                &self.store,
                &self.wait,
                agent_id.trim(),
                unbound,
                Some(state),
                skip,
            )
        }
    }

    pub(super) fn temp_store(name: &str) -> Arc<Store> {
        let dir = std::env::temp_dir().join(format!(
            "linger-mobile-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Arc::new(Store::load(dir))
    }

    pub(super) fn wait_request(id: &str, session_id: &str) -> WaitRequest {
        WaitRequest {
            execution_report: None,
            decision: None,
            request_id: id.into(),
            session_id: session_id.into(),
            composer_id: Some(format!("composer-{id}")),
            message: "需要输入吗？".into(),
            prompt: "需要输入吗？".into(),
            title: None,
            followups: vec!["继续".into()],
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    /// 起一台测试服务：绑 loopback（绑 0.0.0.0 会在跑测试时触发防火墙弹窗）。
    pub(super) fn spawn_server(state: &MobileState, host: Arc<dyn MobileHost>) -> u16 {
        start_with(state.clone(), host, "127.0.0.1", 0)
            .expect("test server should start")
            .port
    }

    /// 手写 HTTP 客户端：服务端 `Connection: close`，读到 EOF 再拆状态行与 body。
    pub(super) fn http(port: u16, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let (status, body) = http_raw(port, method, path, body);
        (status, parse_body(&body))
    }

    pub(super) fn http_raw(
        port: u16,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect test server");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let body_text = body.map(|b| b.to_string()).unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_text.len(),
            body_text
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");
        let text = String::from_utf8_lossy(&raw).to_string();
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .expect("status line");
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (status, body)
    }

    fn enabled_state(token: &str) -> MobileState {
        let state = MobileState::default();
        state.configure(true, token.into());
        state
    }

    #[test]
    fn instruction_inventory_uses_authenticated_session_binding() {
        let store = temp_store("instructions-http");
        store.op_upsert_empty_session("grokbot-inventory-fixture").unwrap();
        store.mutate_sessions(|data| {
            let session = data.sessions.iter_mut().find(|s| s.id == "grokbot-inventory-fixture").unwrap();
            session.workspace = Some(store.dir().to_string_lossy().into_owned());
            session.workspace_source = Some("authoritative".into());
            session.extra.insert("platform".into(), json!("grok-bot"));
        }).unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::new(DirectHost { store, wait: WaitState::default(), mirror: None }));
        let body = json!({"action":"list","sessionId":"grokbot-inventory-fixture"});
        assert_eq!(http(port, "POST", "/api/instructions", Some(body.clone())).0, 401);
        let (status, result) = http(port, "POST", "/api/instructions?k=secret", Some(body));
        assert_eq!(status, 200);
        assert_eq!(result["context"]["engine"], "grok-bot");
        assert_eq!(result["capabilities"]["skill"], "unavailable");
        let (status, _) = http(port, "POST", "/api/instructions?k=secret", Some(json!({
            "action":"content","sessionId":"grokbot-inventory-fixture","contextId":"another-project","resourceId":"arbitrary"
        })));
        assert_eq!(status, 409);
    }

    #[test]
    fn every_api_call_without_the_right_token_is_rejected() {
        let store = temp_store("auth");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );

        assert_eq!(http(port, "GET", "/api/state", None).0, 401, "没带 token");
        assert_eq!(
            http(port, "GET", "/api/state?k=wrong", None).0,
            401,
            "token 不对"
        );
        assert_eq!(http(port, "GET", "/api/state?k=secret", None).0, 200);
        assert_eq!(http(port, "GET", "/api/artifacts/bad", None).0, 401);
        assert_eq!(http(port, "GET", "/api/artifacts/bad?k=wrong", None).0, 401);
        assert_eq!(http(port, "GET", "/api/artifacts/bad?k=secret", None).0, 404);
        assert_eq!(
            http(port, "POST", "/api/busy-auto", Some(json!({}))).0,
            401,
            "忙碌代回也要 token"
        );
        assert_eq!(http(port, "GET", "/api/quick-commands", None).0, 401);
        assert_eq!(http(port, "GET", "/api/session-autonomy", None).0, 401);
        assert_eq!(http(port, "POST", "/api/instructions", Some(json!({"action":"list","sessionId":"fixture"}))).0, 401);
        assert_eq!(http(port, "POST", "/api/session-autonomy", Some(json!({"action":"enroll"}))).0, 401);
        assert_eq!(http(port, "GET", "/api/session-autonomy?k=secret", None).0, 409);
        assert_eq!(http(port, "GET", "/api/session-handoff", None).0, 401);
        assert_eq!(http(port, "POST", "/api/session-handoff", Some(json!({"op":"start"}))).0, 401);
        assert_eq!(http(port, "GET", "/api/session-handoff?k=secret", None).0, 409);
        assert_eq!(http(port, "GET", "/api/workflows", None).0, 401);
        assert_eq!(http(port, "POST", "/api/workflows", Some(json!({"action":"start"}))).0, 401);
        assert_eq!(http(port, "GET", "/api/workflows?k=wrong", None).0, 401);
        assert_eq!(http(port, "GET", "/api/workflows?k=secret", None).0, 409, "authenticated request reaches the host; unavailable hosts do not dispatch");
        assert_eq!(
            http(port, "POST", "/api/quick-commands", Some(json!({}))).0,
            401
        );
    }

    #[test]
    fn quick_commands_use_the_same_phone_auth_and_the_frame_has_no_body() {
        let store = temp_store("quick-commands-auth");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(port, "GET", "/api/quick-commands?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(body["pending"], true, "没同步完不能当成空列表");
        assert!(body.get("text").is_none());
        let (status, denied) = http(
            port,
            "POST",
            "/api/quick-commands?k=secret",
            Some(json!({ "baseUpdatedAt": 0, "commands": [{ "text": "不该写上" }] })),
        );
        assert_eq!(status, 409);
        assert_eq!(denied["pending"], true);
        let (frame_status, frame) = http(port, "GET", "/api/state?k=secret", None);
        assert_eq!(frame_status, 200);
        assert!(frame.get("quickCommandsRev").and_then(|v| v.as_u64()).is_some());
        assert!(frame.get("commands").is_none());
        assert!(!frame.to_string().contains("不该写上"));
    }

    #[test]
    fn a_phone_can_turn_busy_auto_on() {
        let store = temp_store("busy-auto");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(
            port,
            "POST",
            "/api/busy-auto?k=secret",
            Some(json!({
                "sessionId": "desk",
                "enabled": true,
                "untilManual": true,
                "note": "在忙",
            })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["busyAuto"]["sessions"]["desk"]["enabled"], true);
        assert_eq!(body["busyAuto"]["sessions"]["desk"]["note"], "在忙");
        assert!(store.read(|data| data.settings.busy_auto.sessions["desk"].enabled));
        assert!(!store.read(|data| data.settings.busy_auto.enabled));
    }

    #[test]
    fn an_empty_token_lets_nobody_in() {
        // 空 token = 还没配好。`"" == ""` 要是放行，开关刚打开、token 还没生成的
        // 窗口期就是裸奔。
        let store = temp_store("empty-token");
        let state = enabled_state("");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        assert_eq!(http(port, "GET", "/api/state?k=", None).0, 401);
        assert_eq!(http(port, "GET", "/api/state", None).0, 401);
    }

    #[test]
    fn a_disabled_service_refuses_everything_and_drops_clients() {
        let store = temp_store("disabled");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        assert_eq!(http(port, "GET", "/api/state?k=secret", None).0, 200);

        state.configure(false, "secret".into());
        // 带对 token 也一样拒：软停语义是「手机连不上了」，不是「换个门进」。
        assert_eq!(http(port, "GET", "/api/state?k=secret", None).0, 403);
        assert_eq!(state.client_count(), 0);
    }

    #[test]
    fn phone_session_list_reports_the_projected_automation_mode() {
        let store = temp_store("automation-mode-meta");
        let wait = WaitState::default();
        store.op_upsert_empty_session("chatgpt-mode").unwrap();
        for mode in ["unattended", "off", "auto_reply"] {
            store.mutate_sessions(|d| {
                d.sessions[0].extra.insert("sessionAutonomyMode".into(), json!(mode));
            }).unwrap();
            let frame = mobile_state_json(&store, &wait, None);
            assert_eq!(frame["sessions"][0]["sessionAutonomyMode"], mode);
        }
    }

    #[test]
    fn session_meta_includes_grok_bot_agent_fields() {
        let store = temp_store("grokbot-meta");
        let wait = WaitState::default();
        store.op_upsert_empty_session("grokbot-test1").unwrap();
        store
            .mutate_sessions(|s| {
                if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == "grokbot-test1") {
                    sess.extra.insert("platform".into(), json!("grok-bot"));
                    sess.extra.insert("botAgentId".into(), json!("agent-abc"));
                    sess.extra
                        .insert("botAgentName".into(), json!("Demo Agent"));
                }
            })
            .unwrap();
        let frame = mobile_state_json(&store, &wait, None);
        let sessions = frame["sessions"].as_array().expect("sessions");
        let hit = sessions
            .iter()
            .find(|s| s["id"] == "grokbot-test1")
            .expect("grokbot session");
        assert_eq!(hit["platform"], "grok-bot");
        assert_eq!(hit["botAgentId"], "agent-abc");
        assert_eq!(hit["botAgentName"], "Demo Agent");
        assert!(hit["grokMode"].is_null());
        assert!(hit["preferredModel"].is_null());
        assert!(hit["preferredEffort"].is_null());
    }

    #[test]
    fn mixed_session_list_phone_frames_scope_transcripts_waits_and_outbox() {
        let store = temp_store("scoped-session-frame");
        let wait = WaitState::default();
        let visible = "grokbot-current";
        let hidden = "grokbot-other";
        store.op_upsert_empty_session(visible).unwrap();
        store.op_append_message(hidden, "assistant".into(), "foreign transcript".into(), true).unwrap();
        store.mutate_sessions(|data| {
            for session in &mut data.sessions {
                session.extra.insert("botAccountId".into(), json!(if session.id == visible { "current" } else { "other" }));
            }
        }).unwrap();
        wait.enqueue(wait_request("foreign-wait", hidden), None, None);
        let mut frame = mobile_view_state_for_account(&store, &wait, Some(hidden), None, Some("current"));
        let state = enabled_state("secret");
        state.enqueue_outbox(hidden, "foreign draft").unwrap();
        state.attach_outbox(&mut frame, Some(hidden));
        assert_eq!(frame["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(frame["sessions"][0]["id"], visible);
        assert!(frame["viewSessionId"].is_null() && frame["activeSession"].is_null());
        assert!(frame["waitSnapshot"]["sessionFronts"].get(hidden).is_none());
        assert!(frame["outbox"].as_array().unwrap().is_empty());
        assert!(!frame.to_string().contains("foreign transcript"));
        assert!(!frame.to_string().contains("foreign draft"));
    }

    #[test]
    fn mixed_session_list_phone_discards_an_old_durable_queue_before_replay() {
        let store = temp_store("recycled-queue-restart");
        let wait = WaitState::default();
        let session = "cursor-recycled";
        store.op_upsert_empty_session(session).unwrap();
        let state = enabled_state("secret");
        state.set_persist_dir(store.dir());
        state.enqueue_outbox_with_delivery(session, "old draft", &[], Some("old-delivery")).unwrap();
        store.op_delete_session(session).unwrap();
        store.op_restore_session_exact(session).unwrap();
        drop(state);
        let state = enabled_state("secret");
        state.set_persist_dir(store.dir());
        let host = DirectHost { store, wait: wait.clone(), mirror: None };
        let (tx, rx) = mpsc::channel();
        wait.enqueue(wait_request("after-restore", session), None, Some(tx));
        assert!(!state.flush_outbox(session, &host));
        assert!(rx.try_recv().is_err());
        assert_eq!(state.outbox_len(session), 0);
        assert_eq!(state.retired_delivery(session, "old-delivery").as_deref(), Some("cancelled"));
        state.enqueue_outbox_at_generation(session, "new draft", &[], Some("new-delivery"), 1).unwrap();
        assert!(state.flush_outbox(session, &host));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap().to_frame()["payload"]["text"], "new draft");
    }

    #[test]
    fn the_state_frame_names_the_checkout_branch_without_storing_it() {
        let dir = temp_dir("branch-frame");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/feat/phone-sub\n").unwrap();
        // temp_store removes its directory first. It must never share the
        // repository's tag: both helpers may run in the same millisecond.
        let store = temp_store("branch-frame-store");
        assert!(dir.join(".git").join("HEAD").is_file());
        let wait = WaitState::default();
        store.op_upsert_empty_session("s-branch").unwrap();
        store
            .op_restamp_workspace("s-branch", dir.to_str().unwrap())
            .unwrap();
        store.op_upsert_empty_session("mcp-9-1").unwrap();
        store
            .op_stamp_workspace("mcp-9-1", dir.to_str().unwrap())
            .unwrap();

        let frame = mobile_state_json(&store, &wait, Some("s-branch"));
        let sessions = frame["sessions"].as_array().expect("sessions");
        let hit = sessions
            .iter()
            .find(|s| s["id"] == "s-branch")
            .expect("stamped session");
        assert_eq!(hit["gitBranch"], "feat/phone-sub");
        assert_eq!(frame["activeSession"]["gitBranch"], "feat/phone-sub");
        let reported = sessions
            .iter()
            .find(|s| s["id"] == "mcp-9-1")
            .expect("reported session");
        assert!(
            reported["gitBranch"].is_null(),
            "上报章不进项目组，也不读分支"
        );
        let stored = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s-branch")
                .cloned()
                .unwrap()
        });
        let raw = serde_json::to_value(&stored).unwrap();
        assert!(raw.get("gitBranch").is_none(), "分支不落盘");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compose_client_row_carries_the_checkout_branch() {
        let dir = temp_dir("client-branch");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut rows = vec![json!({
            "clientId": "win-1",
            "workspacePaths": [dir.to_str().unwrap()],
        })];
        attach_client_branches(&mut rows);
        assert_eq!(rows[0]["gitBranch"], "main");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_button_mobile_api_requires_auth_and_forwards_exact_pause() {
        let state=enabled_state("resume-secret");
        let port=spawn_server(&state,Arc::new(DirectHost{store:temp_store("resume-api"),wait:WaitState::default(),mirror:None}));
        let payload=json!({"sessionId":"chatgpt-pause","pauseId":"pause-exact","checkOnly":true});
        assert_eq!(http(port,"POST","/api/chatgpt/resume",Some(payload.clone())).0,401);
        assert_eq!(http(port,"POST","/api/chatgpt/resume?k=resume-secret",Some(json!({"sessionId":"chatgpt-pause"}))).0,400);
        let (status,value)=http(port,"POST","/api/chatgpt/resume?k=resume-secret",Some(payload));
        assert_eq!(status,200);assert_eq!(value["sessionId"],"chatgpt-pause");
        assert_eq!(value["pauseId"],"pause-exact");assert_eq!(value["checkOnly"],true);
        state.enqueue_outbox("chatgpt-pause","queued user message").unwrap();
        assert_eq!(http(port,"POST","/api/chatgpt/resume?k=resume-secret",Some(json!({"sessionId":"chatgpt-pause","pauseId":"pause-exact"}))).0,409);
    }

    #[test]
    fn the_state_frame_is_trimmed_to_the_clients_view() {
        let store = temp_store("view");
        let wait = WaitState::default();
        store
            .op_append_message(
                "s1",
                "assistant".into(),
                "\n  \n# 标题\n正文第二行".into(),
                true,
            )
            .unwrap();
        store
            .op_append_message("s1", "user".into(), "回复".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "assistant".into(), "别的会话".into(), true)
            .unwrap();
        wait.enqueue(wait_request("r1", "s1"), None, None);
        wait.enqueue(wait_request("r2", "s2"), None, None);
        // s1 盖了工作区章，s2 没有：手机列表分组靠元数据里的这一项。
        assert!(store.op_stamp_workspace("s1", "C:/ws/alpha").unwrap());

        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait,
                mirror: None,
            }),
        );
        let (status, frame) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        assert_eq!(status, 200);

        // 列表：全部会话都在，但只有元数据，没有 messages。
        let sessions = frame["sessions"].as_array().expect("sessions");
        assert_eq!(sessions.len(), 2);
        for meta in sessions {
            assert!(meta.get("messages").is_none(), "列表不该带消息正文");
        }
        let s1 = sessions.iter().find(|s| s["id"] == "s1").expect("s1");
        assert_eq!(s1["messageCount"], 2);
        assert_eq!(s1["lastRole"], "user");
        assert_eq!(s1["lastPreview"], "回复");
        assert_eq!(s1["workspace"], "C:/ws/alpha");
        assert_eq!(s1["workspaceSource"], "reported", "op_stamp 是上报章");
        let s2 = sessions.iter().find(|s| s["id"] == "s2").expect("s2");
        assert!(
            s2["workspace"].is_null(),
            "没盖章的会话 workspace 为 null（前端归「未归类」）"
        );
        assert!(s2["workspaceSource"].is_null());

        // 视角会话带全量消息；预览取首个非空行。
        assert_eq!(frame["activeSession"]["id"], "s1");
        assert_eq!(
            frame["activeSession"]["messages"].as_array().unwrap().len(),
            2
        );

        // waitSnapshot 按视角：front 属于 s1，别的会话只出现在全局表里。
        assert_eq!(frame["waitSnapshot"]["front"]["requestId"], "r1");
        assert_eq!(frame["waitSnapshot"]["sessionQueueCounts"]["s2"], 1);
        assert_eq!(frame["bridgeConnected"], false);
        assert!(frame.get("cdpConnected").and_then(|v| v.as_bool()).is_some());

        // 看一个不存在的会话：activeSession 为 null，front 为 null。
        let (_, missing) = http(port, "GET", "/api/state?k=secret&view=ghost", None);
        assert!(missing["activeSession"].is_null());
        assert!(missing["waitSnapshot"]["front"].is_null());
    }

    #[test]
    fn waiting_list_frame_carries_the_latest_reply_without_image_bytes() {
        let store = temp_store("tail");
        let wait = WaitState::default();
        store
            .op_append_message(
                "s1",
                "assistant".into(),
                "结论在这里\n\n![shot](data:image/png;base64,AAAA)\n\n还没完".into(),
                true,
            )
            .unwrap();
        store
            .op_append_message("s2", "assistant".into(), "闲着".into(), true)
            .unwrap();
        wait.enqueue(wait_request("r1", "s1"), None, None);

        let frame = mobile_state_json(&store, &wait, None);
        let sessions = frame["sessions"].as_array().expect("sessions");
        let s1 = sessions.iter().find(|s| s["id"] == "s1").expect("s1");
        let tail = &s1["lastMessage"];
        assert_eq!(tail["role"], "assistant");
        let body = tail["body"].as_str().expect("tail body");
        assert!(body.contains("结论在这里"), "{body}");
        assert!(body.contains("还没完"), "{body}");
        assert!(body.contains("[图片]"), "{body}");
        assert!(!body.contains("base64"), "{body}");
        assert_eq!(tail["imagePreviewCount"], 0, "图片在正文中间，不属于开头的附件");
        assert!(!tail["id"].as_str().unwrap_or("").is_empty());
        let s2 = sessions.iter().find(|s| s["id"] == "s2").expect("s2");
        assert!(s2.get("lastMessage").is_none(), "空闲会话不把正文塞进列表帧");

        let viewed = mobile_state_json(&store, &wait, Some("s1"));
        let full = viewed["activeSession"]["messages"][0]["body"]
            .as_str()
            .expect("full body");
        assert!(full.contains("base64"), "打开后的全量帧仍带原图");
    }

    #[test]
    fn list_tail_stamps_only_projected_workflow_results() {
        let result = json!({"version":1,"dispatchId":"dispatch-current","status":"completed","summary":"完成"});
        let footer = format!("结果已核实\n\n```linger-workflow-result\n{result}\n```");
        let malformed = format!("{footer}\n尾部还有正文");
        let store = temp_store("workflow-tail-owner");
        let wait = WaitState::default();
        for (id, dispatch, body) in [
            ("matched", Some("dispatch-current"), footer.as_str()),
            ("foreign", Some("dispatch-other"), footer.as_str()),
            ("quoted", None, footer.as_str()),
            ("malformed", Some("dispatch-current"), malformed.as_str()),
        ] {
            store.op_append_message(id, "user".into(), "检查结果".into(), true).unwrap();
            if let Some(dispatch) = dispatch {
                store.mutate_sessions(|data| {
                    let session = data.sessions.iter_mut().find(|session| session.id == id).unwrap();
                    let question = session.messages.last_mut().unwrap();
                    question.extra.insert("workflowDispatchId".into(), json!(dispatch));
                }).unwrap();
            }
            store.op_append_message(id, "assistant".into(), body.into(), true).unwrap();
            wait.enqueue(wait_request(id, id), None, None);
        }
        let frame = mobile_state_json(&store, &wait, None);
        for session in frame["sessions"].as_array().unwrap() {
            let tail = &session["lastMessage"];
            if session["id"] == "matched" {
                assert_eq!(tail["workflowResultDispatchId"], "dispatch-current");
                assert_eq!(tail["body"], "结果已核实");
            } else {
                assert!(tail.get("workflowResultDispatchId").is_none());
                assert!(tail["body"].as_str().unwrap().contains("```linger-workflow-result"));
            }
        }
        std::fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn list_tail_skips_idle_online_and_caps_long_text() {
        assert!(!list_carries_last_message(&json!({
            "status": "waitingUser",
            "idleOnline": true,
        })));
        assert!(list_carries_last_message(&json!({ "status": "waitingUser" })));
        assert!(list_carries_last_message(&json!({ "status": "replying" })));
        let long = "字".repeat(LIST_TAIL_CHARS + 20);
        assert_eq!(list_tail_body(&long).0.chars().count(), LIST_TAIL_CHARS);
    }

    #[test]
    fn list_tail_counts_prefixed_attachments_separately_from_literal_image_text() {
        let prefix = "![a](data:image/png;base64,QUJD)\n\n![b](data:image/jpeg;base64,QUJD)\n\n";
        let text = "[图片]\n\n保留原文";
        assert_eq!(list_tail_body(&format!("{prefix}{text}")), (format!("[图片]\n\n[图片]\n\n{text}"), 2));
        assert_eq!(list_tail_body(text), (text.to_owned(), 0));
    }

    #[test]
    fn preview_takes_the_first_non_empty_line_and_respects_char_boundaries() {
        assert_eq!(preview("\n\n  第一行  \n第二行"), "第一行");
        let long = "汉".repeat(PREVIEW_CHARS + 40);
        assert_eq!(preview(&long).chars().count(), PREVIEW_CHARS);
        assert_eq!(preview(""), "");
    }

    #[test]
    fn preview_skips_image_markdown_and_labels_image_only_messages() {
        assert_eq!(
            preview("![shot.png](data:image/png;base64,QUJD)\n\n看这张"),
            "看这张"
        );
        assert_eq!(preview("![a](data:image/png;base64,QUJD)\n\n"), "[图片]");
        assert_eq!(
            preview(
                "![a](data:image/png;base64,QUJD)\n\n![b](data:image/jpeg;base64,REVG)\n\n正文"
            ),
            "正文"
        );
        // 只有 data URL 的图才跳：普通外链图片行照旧当文字预览。
        assert_eq!(
            preview("![logo](https://example.com/x.png)"),
            "![logo](https://example.com/x.png)"
        );
    }

    #[test]
    fn ports_out_of_range_fall_back_to_the_default() {
        assert_eq!(clamp_port(7802.0), 7802);
        assert_eq!(clamp_port(0.0), DEFAULT_MOBILE_PORT);
        assert_eq!(clamp_port(f64::NAN), DEFAULT_MOBILE_PORT);
        assert_eq!(clamp_port(70000.0), DEFAULT_MOBILE_PORT);
        assert_eq!(clamp_port(-3.0), DEFAULT_MOBILE_PORT);
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let a = generate_token().expect("token");
        let b = generate_token().expect("token");
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn start_is_claimed_exactly_once() {
        let state = MobileState::default();
        assert!(state.try_claim_start());
        assert!(!state.try_claim_start(), "起动中不该再领号");
        state.abort_start();
        assert!(state.try_claim_start(), "失败后要能重试");
        state.set_port(1234);
        assert!(!state.try_claim_start(), "已在跑就不再起");
    }

    // ---- SSE（步 2）----

    pub(super) fn open_sse(
        port: u16,
        token: &str,
        client: &str,
        view: Option<&str>,
    ) -> std::io::BufReader<TcpStream> {
        use std::io::BufRead;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect sse");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let view_part = view.map(|v| format!("&view={v}")).unwrap_or_default();
        let request = format!(
            "GET /api/events?k={token}&client={client}{view_part} HTTP/1.1\r\nHost: t\r\nConnection: keep-alive\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut reader = std::io::BufReader::new(stream);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("sse response headers");
            if line == "\r\n" {
                break;
            }
        }
        reader
    }

    /// 短超时读下一个非 ping 事件；超时 / 对端关掉 = None。用来断言「这一下不该再推 SSE」。
    pub(super) fn try_next_event(
        reader: &mut std::io::BufReader<TcpStream>,
        timeout: Duration,
    ) -> Option<(String, Value)> {
        use std::io::{BufRead, ErrorKind};
        let _ = reader.get_ref().set_read_timeout(Some(timeout));
        loop {
            let mut event = String::new();
            let mut data = String::new();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => return None,
                    Err(e)
                        if e.kind() == ErrorKind::TimedOut || e.kind() == ErrorKind::WouldBlock =>
                    {
                        return None;
                    }
                    Err(_) => return None,
                    Ok(_) => {}
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("event: ") {
                    event = v.into();
                }
                if let Some(v) = line.strip_prefix("data: ") {
                    data = v.into();
                }
            }
            if event.is_empty() || event == "ping" {
                continue;
            }
            return Some((event, parse_body(&data)));
        }
    }

    /// 读下一个非 ping 事件（event 名, data JSON）。
    pub(super) fn next_event(reader: &mut std::io::BufReader<TcpStream>) -> (String, Value) {
        use std::io::BufRead;
        loop {
            let mut event = String::new();
            let mut data = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("sse line");
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.strip_prefix("event: ") {
                    event = v.into();
                }
                if let Some(v) = line.strip_prefix("data: ") {
                    data = v.into();
                }
            }
            if event.is_empty() || event == "ping" {
                continue;
            }
            return (event, parse_body(&data));
        }
    }

    #[test]
    fn sse_batches_keep_large_history_frames_separate_from_live_steps() {
        let (tx, rx) = mpsc::channel();
        let large_history_len = 12 * 1024 * 1024;
        for frame in ["state".into(), "a".repeat(large_history_len), "b".repeat(large_history_len),
            "tool-1".into(), "tool-2".into()] {
            tx.send(frame).unwrap();
        }
        drop(tx);

        let mut deferred = None;
        assert_eq!(next_sse_batch(&rx, &mut deferred).unwrap(), ["state"]);
        for marker in [b'a', b'b'] {
            let batch = next_sse_batch(&rx, &mut deferred).unwrap();
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].len(), large_history_len);
            assert_eq!(batch[0].as_bytes()[0], marker);
        }
        assert_eq!(next_sse_batch(&rx, &mut deferred).unwrap(), ["tool-1", "tool-2"]);
        assert!(next_sse_batch(&rx, &mut deferred).is_none());
    }

    #[test]
    fn sse_gets_a_first_frame_then_one_per_broadcast() {
        let store = temp_store("sse");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "第一条".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let mut phone = open_sse(port, "secret", "phone-1", Some("s1"));
        let (event, frame) = next_event(&mut phone);
        assert_eq!(event, "state", "连接即推一帧，不必先拉快照");
        assert_eq!(frame["activeSession"]["id"], "s1");
        assert_eq!(
            frame["activeSession"]["messages"].as_array().unwrap().len(),
            1
        );
        assert_eq!(state.client_count(), 1);

        store
            .op_append_message("s1", "user".into(), "第二条".into(), true)
            .unwrap();
        state.broadcast_state(&store, &wait);
        let (_, frame) = next_event(&mut phone);
        assert_eq!(
            frame["activeSession"]["messages"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn switching_the_view_pushes_an_immediate_frame_for_that_client() {
        let store = temp_store("switch-view");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "a".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "assistant".into(), "b".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let mut phone = open_sse(port, "secret", "phone-1", Some("s1"));
        let (_, first) = next_event(&mut phone);
        assert_eq!(first["activeSession"]["id"], "s1");

        let (status, body) = http(
            port,
            "POST",
            "/api/view?k=secret&client=phone-1",
            Some(json!({ "sessionId": "s2" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        let (_, frame) = next_event(&mut phone);
        assert_eq!(frame["activeSession"]["id"], "s2", "切视角要立即回一帧");

        // 没这台手机 → 404，别静默吞掉让前端以为切成了。
        let (status, _) = http(
            port,
            "POST",
            "/api/view?k=secret&client=ghost",
            Some(json!({ "sessionId": "s1" })),
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn detail_execution_is_in_the_authenticated_history_response_without_sse() {
        struct DetailHost { reads: AtomicU64, failed: std::sync::atomic::AtomicBool }
        impl MobileHost for DetailHost {
            fn state_json(&self, view: Option<&str>) -> Value {
                json!({"sessions":[],"activeSession":view.filter(|id| *id == "s1").map(|id|
                    json!({"id":id,"messages":[{"role":"assistant","body":"saved reply"}]}))})
            }
            fn reply(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { panic!("detail must not depend on SSE subscribe") }
            fn mirror_unsubscribe(&self, _: &str, _: &str) { unreachable!() }
            fn mirror_snapshot(&self, _: &str) -> Value { unreachable!() }
            fn mirror_detail(&self, session: &str, composer: &str) -> Result<Value, String> {
                assert_eq!(session, "s1"); assert_eq!(composer, "composer-s1");
                self.reads.fetch_add(1, Ordering::Relaxed);
                if self.failed.load(Ordering::Relaxed) { return Err("source unavailable".into()); }
                Ok(json!({"composerId":composer,"steps":[{"bubbleId":"step-1","kind":"tool","status":"completed"}],"order":["step-1"],"totalSteps":1}))
            }
        }
        let host = Arc::new(DetailHost { reads: AtomicU64::new(0), failed: std::sync::atomic::AtomicBool::new(false) });
        let state = enabled_state("secret");
        let port = spawn_server(&state, host.clone());
        let request = json!({"sessionId":"s1","includeFrame":true,"includeMirror":true,"composerId":"composer-s1"});
        assert_eq!(http(port,"POST","/api/view?k=wrong&client=disconnected",Some(request.clone())).0,401);
        assert_eq!(host.reads.load(Ordering::Relaxed),0);
        let (status, body) = http(port,"POST","/api/view?k=secret&client=disconnected",Some(request.clone()));
        assert_eq!(status,200);
        assert_eq!(body["frame"]["activeSession"]["messages"][0]["body"],"saved reply");
        assert_eq!(body["frame"]["execution"]["order"],json!(["step-1"]));
        let (_, fallback) = http(port,"GET","/api/state?k=secret&view=s1&includeMirror=true&composerId=composer-s1",None);
        assert_eq!(fallback["execution"],body["frame"]["execution"]);
        let (_, plain) = http(port,"GET","/api/state?k=secret&view=s1",None);
        assert!(plain.get("execution").is_none());
        let mut missing_request = request.clone(); missing_request["sessionId"] = json!("missing");
        let (_, missing) = http(port,"POST","/api/view?k=secret",Some(missing_request));
        assert!(missing["frame"].get("execution").is_none());
        assert_eq!(host.reads.load(Ordering::Relaxed),2,"list/disabled/missing views do not read execution");
        host.failed.store(true,Ordering::Relaxed);
        let (status, failed) = http(port,"POST","/api/view?k=secret",Some(request));
        assert_eq!(status,200);
        assert_eq!(failed["frame"]["activeSession"]["messages"][0]["body"],"saved reply");
        assert_eq!(failed["frame"]["executionError"],"source unavailable");
    }

    #[test]
    fn include_frame_validates_cached_history_without_resending_messages() {
        let store = temp_store("history-validator");
        store.op_append_message("s1", "user".into(), "a".repeat(1024 * 1024), true).unwrap();
        store.op_append_message("s1", "assistant".into(), "reply".into(), true).unwrap();
        let port = spawn_server(&enabled_state("secret"), Arc::new(DirectHost {
            store: store.clone(), wait: WaitState::default(), mirror: None,
        }));
        let request = json!({ "sessionId": "s1", "includeFrame": true });
        let (_, first) = http(port, "POST", "/api/view?k=secret", Some(request.clone()));
        let original = &first["frame"]["activeSession"];
        let revision = original["historyRevision"].as_str().unwrap();
        let mut cached = request.clone();
        cached["knownHistoryRevision"] = json!(revision);
        let (_, same) = http(port, "POST", "/api/view?k=secret", Some(cached.clone()));
        let active = &same["frame"]["activeSession"];
        assert_eq!(active["historyUnchanged"], true);
        assert_eq!(active["historyRevision"], revision);
        assert!(active.get("messages").is_none());
        assert!(same["frame"]["waitSnapshot"].is_object());
        let full_bytes = serde_json::to_vec(&first).unwrap().len();
        let validated_bytes = serde_json::to_vec(&same).unwrap().len();
        assert!(validated_bytes < 4096 && full_bytes > 1024 * 1024);
        println!("history-reentry: full_bytes={full_bytes} validated_bytes={validated_bytes}");
        store.mutate_sessions(|file| {
            let session = file.sessions.iter_mut().find(|s| s.id == "s1").unwrap();
            session.messages[0].body.replace_range(500000..500001, "b");
        }).unwrap();
        let (_, changed) = http(port, "POST", "/api/view?k=secret", Some(cached.clone()));
        let updated = &changed["frame"]["activeSession"];
        assert_ne!(updated["historyRevision"], revision);
        assert_eq!(updated["messages"][0]["body"].as_str().unwrap().as_bytes()[500000], b'b');
        cached["knownHistoryRevision"] = updated["historyRevision"].clone();
        store.mutate_sessions(|file| {
            let session = file.sessions.iter_mut().find(|s| s.id == "s1").unwrap();
            session.messages[0].extra.insert("caption".into(), json!("edited attachment"));
        }).unwrap();
        let (_, edited) = http(port, "POST", "/api/view?k=secret", Some(cached));
        assert_eq!(edited["frame"]["activeSession"]["messages"][0]["caption"], "edited attachment");
    }

    #[test]
    fn include_frame_offers_a_bounded_recent_page_before_large_history() {
        let store = temp_store("recent-history");
        store.op_append_message("s1", "user".into(), "short".into(), true).unwrap();
        assert!(stored_recent_history(&store, "s1", false).is_none());
        let image = format!("![scan](data:image/png;base64,{})", "A".repeat(1024 * 1024));
        store.op_append_message("s1", "user".into(), image.clone(), true).unwrap();
        assert!(stored_recent_history(&store, "s1", false).is_none(), "An oversized newest message goes through the full read");
        for i in 0..14 {
            store.op_append_message("s1", "assistant".into(), format!("回复 {i}"), true).unwrap();
        }
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::new(DirectHost {
            store: store.clone(), wait: WaitState::default(), mirror: None,
        }));
        let request = json!({ "sessionId": "s1", "includeFrame": true, "preferRecent": true });
        assert_eq!(http(port, "POST", "/api/view?k=wrong", Some(request.clone())).0, 401);
        let (status, preview) = http(port, "POST", "/api/view?k=secret", Some(request));
        assert_eq!(status, 200);
        assert!(preview.get("frame").is_none());
        let page = &preview["recentSession"];
        assert_eq!(page["messageCount"], 16);
        let (_, full) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        let history = full["activeSession"]["messages"].as_array().unwrap();
        assert_eq!(page["messages"].as_array().unwrap(), &history[4..]);
        assert_eq!(history[1]["body"], image);
        let bytes = serde_json::to_vec(&preview).unwrap().len();
        assert!(bytes < 2048);
        println!("recent-history: first_response_bytes={bytes} full_frame_bytes={}", serde_json::to_vec(&full).unwrap().len());
        let (_, legacy) = http(port, "POST", "/api/view?k=secret", Some(json!({ "sessionId": "s1", "includeFrame": true })));
        assert_eq!(legacy["frame"]["activeSession"]["messages"], full["activeSession"]["messages"]);
        store.mutate_sessions(|file| {
            let session = file.sessions.iter_mut().find(|session| session.id == "s1").unwrap();
            let last = session.messages.last_mut().unwrap();
            last.extra.insert("attachment".into(), json!("large".repeat(10_000)));
        }).unwrap();
        assert!(stored_recent_history(&store, "s1", false).is_none(), "The byte budget includes attachment metadata");
    }

    #[test]
    fn include_frame_delivers_the_idle_transcript_before_global_state_and_execution() {
        let store = temp_store("history-first");
        store.op_append_message("s1", "user".into(), "question".into(), true).unwrap();
        store.op_append_message("s1", "assistant".into(), "answer".repeat(240), true).unwrap();
        store.op_append_message("s2", "assistant".into(), "unrelated".into(), true).unwrap();
        let wait = WaitState::default();
        wait.enqueue(wait_request("other-wait", "s2"), None, None);
        let port = spawn_server(&enabled_state("secret"), Arc::new(DirectHost {
            store: store.clone(), wait, mirror: None,
        }));
        let request = json!({ "sessionId": "s1", "includeFrame": true, "preferRecent": true,
            "historyFirst": true, "includeMirror": true, "composerId": "s1" });
        assert_eq!(http(port, "POST", "/api/view?k=wrong", Some(request.clone())).0, 401);
        let (status, first) = http(port, "POST", "/api/view?k=secret", Some(request));
        assert_eq!(status, 200);
        let page = &first["recentSession"];
        let (_, full) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        assert_eq!(page["id"], "s1");
        assert_eq!(page["messageCount"], 2);
        assert_eq!(page["messages"], full["activeSession"]["messages"]);
        assert!(first.get("frame").is_none() && first.get("execution").is_none());
        let revision = page["historyRevision"].as_str().unwrap();
        let url = format!("/api/state?k=secret&view=s1&knownHistoryRevision={revision}");
        let (_, same) = http(port, "GET", &url, None);
        assert_eq!(same["activeSession"]["historyUnchanged"], true);
        assert!(same["activeSession"].get("messages").is_none());
        assert!(same["waitSnapshot"].is_object() && same["sessions"].as_array().unwrap().len() == 2);
        store.op_append_message("s1", "assistant".into(), "new reply".into(), true).unwrap();
        let (_, changed) = http(port, "GET", &url, None);
        assert_eq!(changed["activeSession"]["messages"][2]["body"], "new reply");
    }

    #[test]
    fn include_frame_reads_history_while_sse_is_disconnected() {
        let store = temp_store("include-frame-disconnected");
        store.op_append_message("s1", "assistant".into(), "saved history".into(), true).unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::new(DirectHost {
            store,
            wait: WaitState::default(),
            mirror: None,
        }));
        let (status, body) = http(port, "POST", "/api/view?k=secret&client=reconnecting",
            Some(json!({ "sessionId": "s1", "includeFrame": true })));
        assert_eq!(status, 200);
        assert_eq!(body["frame"]["activeSession"]["id"], "s1");
        assert_eq!(body["frame"]["activeSession"]["messages"][0]["body"], "saved history");
        let (status, _) = http(port, "POST", "/api/view?k=wrong&client=reconnecting",
            Some(json!({ "sessionId": "s1", "includeFrame": true })));
        assert_eq!(status, 401, "Disconnected history still requires authentication");
    }

    #[test]
    fn include_frame_returns_the_session_on_http_and_skips_the_extra_sse() {
        let store = temp_store("include-frame");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "a".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "assistant".into(), "b".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let mut phone = open_sse(port, "secret", "phone-1", Some("s1"));
        let (_, first) = next_event(&mut phone);
        assert_eq!(first["activeSession"]["id"], "s1");

        let (status, body) = http(
            port,
            "POST",
            "/api/view?k=secret&client=phone-1",
            Some(json!({ "sessionId": "s2", "includeFrame": true })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["frame"]["activeSession"]["id"], "s2");
        assert_eq!(
            body["frame"]["activeSession"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            try_next_event(&mut phone, Duration::from_millis(250)).is_none(),
            "includeFrame 不应再经 SSE 推同一帧"
        );
        let _ = phone
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(3)));

        let (status, body) = http(
            port,
            "POST",
            "/api/view?k=secret&client=phone-1",
            Some(json!({ "sessionId": "s1" })),
        );
        assert_eq!(status, 200);
        assert!(body.get("frame").is_none(), "不带 includeFrame 仍只回 ok");
        let (_, frame) = next_event(&mut phone);
        assert_eq!(frame["activeSession"]["id"], "s1");
    }

    // ---- 手机回复（步 3）----

    #[test]
    fn asynchronous_phone_reply_is_authenticated_and_resolves_only_once() {
        let store = temp_store("reply-receipt-http");
        let wait = WaitState::default();
        store.op_append_message("s1", "assistant".into(), "waiting".into(), true).unwrap();
        let (tx, rx) = mpsc::channel();
        wait.enqueue(wait_request("receipt-r1", "s1"), Some("client".into()), Some(tx));
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::new(DirectHost { store: store.clone(), wait: wait.clone(), mirror: None }));
        let body = json!({ "sessionId": "s1", "text": "async answer", "requestId": "phone-http-test" });
        assert_eq!(http(port, "POST", "/api/reply", Some(body.clone())).0, 401);
        assert_eq!(http(port, "GET", "/api/reply-status?requestId=phone-http-test&sessionId=s1", None).0, 401);
        assert_eq!(http(port, "POST", "/api/reply?k=secret", Some(body.clone())).0, 202);
        let path = "/api/reply-status?k=secret&requestId=phone-http-test&sessionId=s1";
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let (status, result) = http(port, "GET", path, None);
            if status == 200 { assert_eq!(result["ok"], true); break; }
            assert_eq!(status, 202);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(http(port, "POST", "/api/reply?k=secret", Some(body)).0, 200);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap().to_frame()["payload"]["text"], "async answer");
        assert!(!wait.has_pending_for_session("s1"));
        assert_eq!(state.outbox_len("s1"), 0, "A retry must not queue a second copy");
        assert_eq!(store.read(|d| d.sessions.sessions.iter().find(|s| s.id == "s1").unwrap().messages.iter().filter(|m| m.role == "user").count()), 1);
    }

    #[test]
    fn missing_phone_reply_can_recover_with_its_original_id_only_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let store = temp_store("original-reply-recovery");
        let account = managed_fixture("reply-recovery", 1, "secret");
        let state = enabled_state("secret");
        state.set_persist_dir(store.dir());
        state.install_account(&account).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let sent = calls.clone();
        let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
            known: Arc::new(Mutex::new(HashMap::new())),
            send: Box::new(move |text, id| {
                assert_eq!((text, id), ("original caption", "phone-missing"));
                sent.fetch_add(1, Ordering::SeqCst);
                Ok(json!(true))
            }),
        });
        let query = "k=secret&workspaceId=managed-workspace&generation=1";
        let poll = request("GET", "/api/reply-status", &format!("{query}&requestId=phone-missing&sessionId=s1"));
        let read = |state: &MobileState| {
            let Dispatch::Response(response) = dispatch(state, &host, &poll, Transport::Local) else {
                panic!("expected JSON receipt");
            };
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            (response.status, body)
        };
        let (status, receipt) = read(&state);
        assert_eq!(status, 404);
        assert_eq!(receipt["requestId"], "phone-missing");
        assert_eq!(receipt["deliveryUnknown"], true);
        assert_eq!(receipt["retryOriginal"], true);

        let mut original = request("POST", "/api/reply", query);
        original.body = json!({
            "sessionId": "s1", "requestId": "phone-missing", "text": "original caption",
            "images": [{"name": "original.png", "mimeType": "image/png", "data": "YQ=="}],
        }).to_string();
        let mut retry = request("POST", "/api/reply", &format!("{query}&retryOriginal=1"));
        retry.body = original.body.clone();
        assert_eq!(status_of(dispatch(&enabled_state("secret"), &host, &retry, Transport::Local)), 409);
        assert_eq!(status_of(dispatch(&state, &host, &retry, Transport::Local)), 202);
        // The initial upload can still show up after the phone recovers it.
        assert!(matches!(status_of(dispatch(&state, &host, &original, Transport::Local)), 200 | 202));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let (status, value) = read(&state);
            if status == 200 {
                assert_eq!(value["accepted"], true);
                break;
            }
            assert_eq!(status, 202);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(status_of(dispatch(&state, &host, &retry, Transport::Local)), 409);
        let restored = enabled_state("secret");
        restored.set_persist_dir(store.dir());
        restored.install_account(&account).unwrap();
        assert_eq!(read(&restored).1["accepted"], true);
        assert_eq!(status_of(dispatch(&restored, &host, &retry, Transport::Local)), 409);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn a_phone_reply_resolves_the_wait_and_lands_in_the_session() {
        let store = temp_store("reply");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "需要输入吗？".into(), true)
            .unwrap();
        let (tx, rx) = mpsc::channel();
        wait.enqueue(wait_request("r1", "s1"), Some("client".into()), Some(tx));

        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "手机上答的" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);

        // MCP 那头要收到 resolve 帧——这是「和桌面按发送等价」的判据。
        let frame = rx.recv().expect("bridge resolve frame").to_frame();
        assert_eq!(frame["type"], "resolve");
        assert_eq!(frame["payload"]["text"], "手机上答的");

        // user 消息落盘，等待被摘掉。
        let snapshot = store.snapshot();
        let session = snapshot
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == "s1")
            .expect("session s1");
        assert_eq!(session.messages.last().unwrap().role, "user");
        assert_eq!(session.messages.last().unwrap().body, "手机上答的");
        assert!(!wait.has_pending_for_session("s1"));

        // 没有等待时再发：进 outbox 排队（queued:true），**不落盘**——消息要等下一条等待
        // 到达时才真正投出去，这时候落盘会让会话里出现一条 agent 根本没收到的「回复」。
        let before = session.messages.len();
        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "多余的一条" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["queued"], true);
        assert_eq!(body["position"], 1);
        let after = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s1")
                .map(|s| s.messages.len())
                .unwrap_or(0)
        });
        assert_eq!(after, before);
        assert_eq!(state.outbox_len("s1"), 1);

        // `queue:false` 保留旧语义：没有等待就 ok:false、不排队。
        let (_, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "只想立刻发", "queue": false })),
        );
        assert_eq!(body["ok"], false);
        assert_eq!(state.outbox_len("s1"), 1, "queue:false 不入队");
    }

    #[test]
    fn a_queued_message_is_delivered_when_the_sessions_next_wait_arrives() {
        let store = temp_store("outbox-flush");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "先干活".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: wait.clone(),
            mirror: None,
        });
        let port = spawn_server(&state, Arc::clone(&host));

        // agent 回复中（没有等待）：两条都排队，顺序保留。
        for text in ["第一条", "第二条"] {
            let (_, body) = http(
                port,
                "POST",
                "/api/reply?k=secret",
                Some(json!({ "sessionId": "s1", "text": text })),
            );
            assert_eq!(body["queued"], true, "{text}");
            assert!(body["outboxTs"].as_i64().is_some());
        }
        // 正在看 s1 的帧带全文，别的视角只带条数。
        let (_, frame) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        assert_eq!(frame["outbox"].as_array().unwrap().len(), 2);
        assert_eq!(frame["outbox"][0]["text"], "第一条");
        assert_eq!(frame["outboxCounts"]["s1"], 2);
        let (_, other) = http(port, "GET", "/api/state?k=secret&view=s2&outboxView=s1", None);
        assert_eq!(
            other["outbox"].as_array().unwrap().len(),
            0,
            "别的视角不带全文"
        );
        assert_eq!(other["outboxCounts"]["s1"], 2);
        let (_, light) = http(port, "GET", "/api/state?k=secret&outboxView=s1", None);
        assert!(light["activeSession"].is_null() && light["viewSessionId"].is_null());
        assert_eq!(light["outboxSessionId"], "s1");
        assert_eq!(light["outbox"], frame["outbox"]);
        assert!(light["outboxTs"].as_i64().unwrap() >= light["outbox"][1]["ts"].as_i64().unwrap());
        let (_, list) = http(port, "GET", "/api/state?k=secret", None);
        assert!(list["outbox"].as_array().unwrap().is_empty());
        assert_eq!(list["outboxCounts"]["s1"], 2);

        // 等待到达 → 冲刷：只投队首一条（一条等待只能回一次），第二条继续排着。
        let (tx, rx) = mpsc::channel();
        wait.enqueue(wait_request("r1", "s1"), Some("client".into()), Some(tx));
        assert!(state.flush_outbox("s1", host.as_ref()), "队首该投出去");
        let frame = rx.recv().expect("bridge resolve frame").to_frame();
        assert_eq!(frame["payload"]["text"], "第一条");
        assert!(!wait.has_pending_for_session("s1"), "等待已被队首消息回掉");
        assert_eq!(state.outbox_len("s1"), 1);
        let last = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s1")
                .and_then(|s| s.messages.last().cloned())
                .unwrap()
        });
        assert_eq!((last.role.as_str(), last.body.as_str()), ("user", "第一条"));

        // 没有等待时冲刷什么都不发生，队列原样。
        assert!(!state.flush_outbox("s1", host.as_ref()));
        assert_eq!(state.outbox_len("s1"), 1);

        // 关掉手机同步 = 队列清空；再开回来也不复活（用户关的时候就该当没发过）。
        state.configure(false, "secret".into());
        assert_eq!(state.outbox_len("s1"), 0, "关开关要把手机排的队一起清掉");
        state.configure(true, "secret".into());
        assert_eq!(state.outbox_len("s1"), 0);

        // 有等待时 reply 永远是普通回复、不进队列——队列里不能留下一条去答下一个问题。
        wait.enqueue(wait_request("r2", "s1"), None, None);
        let (_, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "正好赶上" })),
        );
        assert_eq!(body["ok"], true);
        assert!(body.get("queued").is_none(), "有等待就是普通回复，不算排队");
        assert_eq!(state.outbox_len("s1"), 0);
        assert!(!wait.has_pending_for_session("s1"));
        state.enqueue_outbox("s1", "再排一条").unwrap();

        // 撤回剩下那条。
        let (_, frame) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        let id = frame["outbox"][0]["id"].as_str().unwrap().to_string();
        let (_, body) = http(
            port,
            "POST",
            "/api/outbox/remove?k=secret",
            Some(json!({ "sessionId": "s1", "id": id })),
        );
        assert_eq!(body["removed"], true);
        assert_eq!(state.outbox_len("s1"), 0);
        let (_, body) = http(
            port,
            "POST",
            "/api/outbox/remove?k=secret",
            Some(json!({ "sessionId": "s1", "id": "nope" })),
        );
        assert_eq!(body["removed"], false, "撤回不存在的条目不算成功");
    }

    struct ChatgptOutboxHost {
        send: Box<dyn Fn(&str, &str) -> Result<Value, String> + Send + Sync>,
    }

    #[test]
    fn queued_phone_receipts_keep_position_and_deliver_once_when_ready() {
        let state = enabled_state("secret");
        let (head, ..) = state.enqueue_outbox_with_delivery("chatgpt-test", "first", &[], Some("phone-first")).unwrap();
        state.enqueue_outbox_with_delivery("chatgpt-test", "second", &[], Some("phone-second")).unwrap();
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (can_send, sent) = (ready.clone(), calls.clone());
        let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
            known: Arc::new(Mutex::new(HashMap::new())),
            send: Box::new(move |text, delivery| {
                if !can_send.load(std::sync::atomic::Ordering::SeqCst) { return Ok(json!(false)); }
                assert_eq!((text, delivery), ("second", "phone-second"));
                sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(json!(true))
            }),
        });
        let poll = || {
            let Dispatch::Response(response) = dispatch(&state, &host,
                &request("GET", "/api/reply-status", "k=secret&requestId=phone-second&sessionId=chatgpt-test"), Transport::Local)
                else { panic!("expected JSON") };
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        assert_eq!(poll()["position"], 2);
        let Dispatch::Response(retry) = deliver_phone_reply(&state, &host, "chatgpt-test", "second", &[], true, Some("phone-second"))
            else { panic!("expected JSON") };
        assert_eq!(serde_json::from_slice::<Value>(&retry.body).unwrap()["position"], 2);
        state.remove_outbox_checked("chatgpt-test", &head).unwrap();
        assert_eq!(poll()["position"], 1, "polls report the current queue position");
        state.inner.lock().unwrap().outbox.get_mut("chatgpt-test").unwrap()[0].status = "unknown".into();
        assert_eq!(poll()["deliveryUnknown"], true);
        assert_ne!(poll()["queued"], true);
        assert!(!state.flush_outbox("chatgpt-test", host.as_ref()), "uncertain heads cannot be replayed");
        state.inner.lock().unwrap().outbox.get_mut("chatgpt-test").unwrap()[0].status = "queued".into();
        ready.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(state.flush_outbox("chatgpt-test", host.as_ref()));
        assert_eq!(poll()["accepted"], true);
        assert!(!state.flush_outbox("chatgpt-test", host.as_ref()));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn previous_host_rejection_cannot_override_queued_removed_or_edited_phone_intents() {
        let known=Arc::new(Mutex::new(HashMap::from([("failure-original".into(),
            json!({"ok":false,"deliveryRejected":true,"error":"previous failed attempt"}))])));
        let host:Arc<dyn MobileHost>=Arc::new(ReviewedOutboxHost{known,send:Box::new(|_,_|panic!("status queries cannot send"))});
        let poll=request("GET","/api/reply-status","k=secret&requestId=failure-original&sessionId=chatgpt-test");
        for edit in [false,true] {
            let state=enabled_state("secret");
            let (id, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","original",&[],Some("failure-original")).unwrap();
            let read=||{
                let Dispatch::Response(response)=dispatch(&state,&host,&poll,Transport::Local) else{panic!("JSON");};
                serde_json::from_slice::<Value>(&response.body).unwrap()
            };
            assert_eq!(read()["queued"],true);
            assert_ne!(read()["deliveryRejected"],true);
            if edit {state.update_outbox("chatgpt-test",&id,"edited").unwrap();}
            else {assert!(state.remove_outbox_checked("chatgpt-test",&id).unwrap());}
            assert_eq!(read()["deliveryCancelled"],true);
            assert_ne!(read()["deliveryRejected"],true);
        }
    }

    #[test]
    fn rejected_phone_receipt_preserves_worker_error_and_never_claims_removal() {
        let state = enabled_state("secret");
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
            known: Arc::new(Mutex::new(HashMap::new())),
            send: Box::new(move |_,_| {
                count.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                Err("fixture: desktop connection unavailable".into())
            }),
        });
        let mut submit = request("POST","/api/reply","k=secret");
        submit.body=json!({"sessionId":"chatgpt-test","text":"with image","requestId":"failure-original"}).to_string();
        assert_eq!(status_of(dispatch(&state,&host,&submit,Transport::Local)),202);
        let poll=request("GET","/api/reply-status","k=secret&requestId=failure-original&sessionId=chatgpt-test");
        let deadline=std::time::Instant::now()+Duration::from_secs(3);
        loop {
            let Dispatch::Response(response)=dispatch(&state,&host,&poll,Transport::Local) else{panic!("JSON");};
            if response.status!=202 {
                assert_eq!(response.status,500);
                let value:Value=serde_json::from_slice(&response.body).unwrap();
                assert_eq!(value["error"],"fixture: desktop connection unavailable");
                assert_eq!(value["deliveryRejected"],true);
                assert_ne!(value["deliveryCancelled"],true);
                break;
            }
            assert!(std::time::Instant::now()<deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(status_of(dispatch(&state,&host,&submit,Transport::Local)),500);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),1);
        // After memory receipts are lost, an old rejected summary still must
        // not pretend that the user cancelled or edited their message.
        let restored=enabled_state("secret");
        restored.inner.lock().unwrap().outbox_delivery_receipts=state.inner.lock().unwrap().outbox_delivery_receipts.clone();
        let Dispatch::Response(response)=dispatch(&restored,&host,&poll,Transport::Local) else{panic!("JSON");};
        let value:Value=serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["deliveryRejected"],true);
        assert_ne!(value["deliveryCancelled"],true);
        assert!(!value["error"].as_str().unwrap().contains("被编辑"));
    }

    #[test]
    fn live_phone_submission_remains_pending_until_its_worker_finishes() {
        let state = enabled_state("secret");
        let (release, blocked) = mpsc::channel();
        let (entered, ready) = mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_calls = calls.clone();
        let body = json!({"sessionId":"chatgpt-test","text":"one prompt","requestId":"phone-live-worker"});
        assert_eq!(status_of(state.reply_receipts.start("phone-live-worker", &body, move || {
            worker_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            json_response(200, &json!({"ok":true,"accepted":true}))
        })), 202);
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let known = Arc::new(Mutex::new(HashMap::from([("phone-live-worker".into(),
            json!({"ok":false,"deliveryUnknown":true,"error":"reserved sending entry"}))])));
        let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
            known: known.clone(), send: Box::new(|_,_| panic!("poll must never send")),
        });
        let poll = || dispatch(&state, &host,
            &request("GET", "/api/reply-status", "k=secret&requestId=phone-live-worker&sessionId=chatgpt-test"), Transport::Local);
        for _ in 0..3 {
            let Dispatch::Response(response) = poll() else { panic!("expected JSON") };
            let value: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(response.status, 202);
            assert_eq!(value["ok"], true);
            assert_eq!(value["pending"], true);
            assert_ne!(value["deliveryUnknown"], true);
        }
        assert_eq!(status_of(state.reply_receipts.start("phone-live-worker", &body,
            || panic!("pending request replayed"))), 202);
        known.lock().unwrap().insert("phone-live-worker".into(), json!({"ok":true,"accepted":true}));
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while status_of(poll()) == 202 {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(status_of(poll()), 200);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Without a live worker, a persisted reservation remains conservative.
        known.lock().unwrap().insert("orphaned-request".into(), json!({"ok":false,"deliveryUnknown":true}));
        let Dispatch::Response(response) = dispatch(&state, &host,
            &request("GET", "/api/reply-status", "k=secret&requestId=orphaned-request&sessionId=chatgpt-test"), Transport::Local)
            else { panic!("expected JSON") };
        assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["deliveryUnknown"], true);
    }

    struct ReviewedOutboxHost {
        send:Box<dyn Fn(&str,&str)->Result<Value,String>+Send+Sync>,
        known:Arc<Mutex<HashMap<String,Value>>>,
    }
    impl MobileHost for ReviewedOutboxHost {
        fn state_json(&self,_:Option<&str>)->Value{json!({})}
        fn reply(&self,_:&str,_:&str)->Result<Value,String>{panic!("delivery ID is mandatory in reviewed outbox fixture")}
        fn reply_with_delivery(&self,_:&str,text:&str,_:&[Value],delivery:&str)->Result<Value,String>{(self.send)(text,delivery)}
        fn reply_delivery_status(&self,_:&str,delivery:&str)->Option<Value>{self.known.lock().unwrap().get(delivery).cloned()}
        fn cancelled_reply_delivery(&self, session: &str, id: &str) -> Option<Value> {
            self.reply_delivery_status(session, id).filter(|receipt| receipt["deliveryCancelled"] == true)
        }
        fn mirror_subscribe(&self,_:&str,_:&str)->Result<Value,String>{Ok(json!({}))}
        fn mirror_unsubscribe(&self,_:&str,_:&str){}
        fn mirror_snapshot(&self,_:&str)->Value{json!({})}
    }

    #[test]
    fn phone_new_question_never_bypasses_an_older_queued_or_unknown_delivery() {
        for blocked in ["held", "unknown", "sending"] {
            let state = enabled_state("secret");
            let store = temp_store(&format!("phone-fifo-{blocked}"));
            std::fs::create_dir_all(store.dir()).unwrap();
            state.set_persist_dir(store.dir());
            let (head, ..) = state.enqueue_outbox_with_delivery("chatgpt-test", "older", &[], Some("older-id")).unwrap();
            if blocked == "held" {
                assert!(state.hold_outbox("chatgpt-test", &head));
            } else {
                state.inner.lock().unwrap().outbox.get_mut("chatgpt-test").unwrap()[0].status = blocked.into();
            }
            let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
                known: Arc::new(Mutex::new(HashMap::new())),
                send: Box::new(|_, _| panic!("a new question must not bypass the older head")),
            });
            let response = match deliver_phone_reply(&state, &host, "chatgpt-test", "newer", &[], true, Some("newer-id")) {
                Dispatch::Response(response) => response,
                _ => panic!("expected JSON reply"),
            };
            assert_eq!(response.status, 200);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["queued"], true);
            assert_eq!(state.outbox_len("chatgpt-test"), 2);
            assert_eq!(state.outbox_delivery("chatgpt-test", "newer-id").unwrap().text, "newer");
            assert_eq!(state.outbox_delivery("chatgpt-test", "older-id").unwrap().text, "older");
        }
    }

    #[test]
    fn queued_phone_receipts_report_native_pre_submit_cancellation_after_restart() {
        let store = temp_store("grok-bot-cancel-before-submit");
        std::fs::create_dir_all(store.dir()).unwrap();
        let state = enabled_state("secret");
        state.set_persist_dir(store.dir());
        let session = "grokbot-test";
        let id = "phone-cancelled";
        state.enqueue_outbox_with_delivery(session, "queued text", &[], Some(id)).unwrap();
        state.inner.lock().unwrap().outbox_delivery_receipts.entry(session.into()).or_default()
            .insert(id.into(), "accepted".into());
        assert!(persist_outbox(&state.inner.lock().unwrap()));
        let host: Arc<dyn MobileHost> = Arc::new(ReviewedOutboxHost {
            known: Arc::new(Mutex::new(HashMap::from([(id.into(), json!({
                "ok":false,"deliveryCancelled":true,"requestId":id,
            }))]))),
            send: Box::new(|_, _| panic!("an already cancelled native intent must never be submitted")),
        });
        let mut retry = request("POST", "/api/reply", "k=secret");
        retry.body = json!({"sessionId":session,"requestId":id,"text":"queued text"}).to_string();
        let Dispatch::Response(result) = dispatch(&state, &host, &retry, Transport::Local) else {
            panic!("expected a cancellation response");
        };
        assert_eq!(result.status, 409);
        assert_eq!(serde_json::from_slice::<Value>(&result.body).unwrap()["deliveryCancelled"], true);
        assert_eq!(state.outbox_len(session), 0);
        let restored = enabled_state("secret");
        restored.set_persist_dir(store.dir());
        assert_eq!(restored.retired_delivery(session, id).as_deref(), Some("cancelled"));
        let poll = request("GET", "/api/reply-status", &format!("k=secret&sessionId={session}&requestId={id}"));
        let Dispatch::Response(result) = dispatch(&restored, &host, &poll, Transport::Local) else {
            panic!("expected a cancellation receipt");
        };
        assert_eq!(result.status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&result.body).unwrap()["deliveryCancelled"], true);
    }

    #[test]
    fn chatgpt_lifecycle_mobile_queue_survives_restart_and_requires_manual_send() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        struct LifecycleHost { revision: AtomicU64, calls: AtomicUsize }
        impl MobileHost for LifecycleHost {
            fn state_json(&self, _: Option<&str>) -> Value { json!({}) }
            fn reply(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn reply_with_delivery(&self, _: &str, text: &str, images: &[Value], delivery: &str) -> Result<Value, String> {
                assert_eq!((text, delivery), ("old draft", "original"));
                assert_eq!(images[0]["data"], "AA==");
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!(true))
            }
            fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { Ok(json!({})) }
            fn mirror_unsubscribe(&self, _: &str, _: &str) {}
            fn mirror_snapshot(&self, _: &str) -> Value { json!({}) }
            fn chatgpt_lifecycle_revision(&self, _: &str) -> u64 { self.revision.load(Ordering::SeqCst) }
            fn guard_chatgpt_lifecycle(&self, id: &str, expected: u64) -> Result<(), String> {
                if self.chatgpt_lifecycle_revision(id) == expected { Ok(()) } else { Err("lifecycle changed".into()) }
            }
        }
        let store = temp_store("chatgpt-lifecycle-queue");
        std::fs::create_dir_all(store.dir()).unwrap();
        let state = enabled_state("lifecycle-test");
        state.set_persist_dir(store.dir());
        let id = "chatgpt-test";
        let images = vec![json!({"name":"kept.png","mimeType":"image/png","data":"AA=="})];
        state.enqueue_outbox_at_revision(id, "old draft", &images, Some("original"), 0, 0).unwrap();
        let restarted = enabled_state("lifecycle-test");
        restarted.set_persist_dir(store.dir());
        let lifecycle = Arc::new(LifecycleHost { revision: AtomicU64::new(1), calls: AtomicUsize::new(0) });
        let host: Arc<dyn MobileHost> = lifecycle.clone();
        assert_eq!(status_of(deliver_phone_reply_at_generation(
            &restarted, &host, id, "stale upload", &[], true, Some("stale"), 0, 0,
        )), 409);
        assert!(!restarted.flush_outbox(id, host.as_ref()));
        assert_eq!(lifecycle.calls.load(Ordering::SeqCst), 0);
        let mut frame = json!({"sessions":[{"id":id,"chatgptLifecycle":{"state":"active","revision":1}}]});
        restarted.attach_outbox(&mut frame, Some(id));
        assert_eq!(frame["outbox"][0]["lifecycleHeld"], true);
        let mut req = request("POST", "/api/outbox/lifecycle", "k=lifecycle-test");
        req.body = json!({"sessionId":id,"id":"original","deliveryId":"original","action":"resume"}).to_string();
        assert_eq!(status_of(dispatch(&restarted, &host, &req, Transport::Local)), 200);
        assert!(restarted.flush_outbox(id, host.as_ref()));
        assert_eq!(lifecycle.calls.load(Ordering::SeqCst), 1);
        assert!(!restarted.flush_outbox(id, host.as_ref()));
        assert_eq!(restarted.outbox_len(id), 0);
    }

    #[test]
    fn uncertain_recovery_preserves_fifo_images_and_rejects_stale_or_active_actions(){
        let store=temp_store("uncertain-recovery");std::fs::create_dir_all(store.dir()).unwrap();
        let state=enabled_state("secret");state.set_persist_dir(store.dir());
        let images=vec![json!({"name":"kept.png","mimeType":"image/png","data":"AA=="})];
        let (a, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","original",&images,Some("delivery-A")).unwrap();
        let (b, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","second",&[],Some("delivery-B")).unwrap();
        assert!(state.retry_unknown_outbox_checked("chatgpt-test",&a,"delivery-A",0).is_err());
        {let mut inner=state.inner.lock().unwrap();inner.outbox.get_mut("chatgpt-test").unwrap()[0].status="unknown".into();}
        assert!(state.retry_unknown_outbox_checked("chatgpt-test",&b,"delivery-B",0).is_err());
        {state.inner.lock().unwrap().outbox_sending.insert("chatgpt-test".into());}
        assert!(state.retry_unknown_outbox_checked("chatgpt-test",&a,"delivery-A",0).is_err());
        {state.inner.lock().unwrap().outbox_sending.remove("chatgpt-test");}
        {let mut inner=state.inner.lock().unwrap();inner.account_managed=true;inner.auth_owner="another-account".into();}
        assert!(state.retry_unknown_outbox_checked("chatgpt-test",&a,"delivery-A",0).is_err());
        let foreign_host=ReviewedOutboxHost{known:Arc::new(Mutex::new(HashMap::new())),send:Box::new(|_,_|panic!("another account's queue must never submit"))};
        assert!(!state.flush_outbox("chatgpt-test",&foreign_host));
        assert!(!state.inner.lock().unwrap().outbox_sending.contains("chatgpt-test"),"foreign queues cannot leave a permanent in-flight reservation");
        {let mut inner=state.inner.lock().unwrap();inner.account_managed=false;inner.auth_owner=String::new();}
        let replacement=state.retry_unknown_outbox_checked("chatgpt-test",&a,"delivery-A",0).unwrap();
        assert_ne!(replacement,"delivery-A");assert!(state.retry_unknown_outbox_checked("chatgpt-test",&a,"delivery-A",0).is_err());
        let head=state.outbox_delivery("chatgpt-test",&a).unwrap();assert_eq!(head.images,images);assert_eq!(head.text,"original");assert_eq!(head.status,"queued");
        assert_eq!(state.inner.lock().unwrap().outbox["chatgpt-test"][1].id,b);
        let restored=enabled_state("secret");restored.set_persist_dir(store.dir());
        assert_eq!(restored.outbox_delivery("chatgpt-test",&a).unwrap().delivery_id,replacement);
        assert_eq!(restored.retired_delivery("chatgpt-test","delivery-A").as_deref(),Some("superseded"));
    }

    #[test]
    fn uncertain_recovery_http_requires_confirmation_and_late_acceptance_wins(){
        let state=enabled_state("secret");
        let (id, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","original",&[],Some("delivery-original")).unwrap();
        state.enqueue_outbox_with_delivery("chatgpt-test","next",&[],Some("delivery-next")).unwrap();
        state.inner.lock().unwrap().outbox.get_mut("chatgpt-test").unwrap()[0].status="unknown".into();
        let known=Arc::new(Mutex::new(HashMap::new()));
        let host:Arc<dyn MobileHost>=Arc::new(ReviewedOutboxHost{known:known.clone(),send:Box::new(|_,_|panic!("Recovery HTTP only queues, never submits a prompt"))});
        let call=|confirmed:bool|{
            let mut req=request("POST","/api/outbox/retry","k=secret");
            req.body=json!({"sessionId":"chatgpt-test","id":id,"deliveryId":"delivery-original","confirmedUnsent":confirmed}).to_string();
            let Dispatch::Response(response)=dispatch(&state,&host,&req,Transport::Local)else{panic!("JSON response")};
            (response.status,serde_json::from_slice::<Value>(&response.body).unwrap())
        };
        assert_eq!(call(false).0,400);assert_eq!(state.outbox_len("chatgpt-test"),2);
        known.lock().unwrap().insert("delivery-original".into(),json!({"ok":true,"accepted":true,"requestId":"delivery-original"}));
        let (status,result)=call(true);assert_eq!(status,200);assert_eq!(result["accepted"],true);
        assert_eq!(state.outbox_len("chatgpt-test"),1);assert_eq!(state.inner.lock().unwrap().outbox["chatgpt-test"][0].delivery_id,"delivery-next");
        assert_eq!(call(true).1["accepted"],true);assert_eq!(state.outbox_len("chatgpt-test"),1);
    }

    #[test]
    fn uncertain_recovery_failed_save_rolls_back_the_original_receipt(){
        let store=temp_store("uncertain-recovery-save-failure");std::fs::create_dir_all(store.dir()).unwrap();
        let state=enabled_state("secret");state.set_persist_dir(store.dir());
        let (id, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","original",&[],Some("delivery-original")).unwrap();
        {let mut inner=state.inner.lock().unwrap();inner.outbox.get_mut("chatgpt-test").unwrap()[0].status="unknown".into();assert!(persist_outbox(&inner));}
        let path=store.dir().join(OUTBOX_FILE);let original=std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();std::fs::create_dir(&path).unwrap();
        assert!(state.retry_unknown_outbox_checked("chatgpt-test",&id,"delivery-original",0).unwrap_err().contains("outbox_persist_failed"));
        let row=state.outbox_delivery("chatgpt-test",&id).unwrap();assert_eq!(row.delivery_id,"delivery-original");assert_eq!(row.status,"unknown");
        assert_ne!(state.retired_delivery("chatgpt-test","delivery-original").as_deref(),Some("superseded"));
        std::fs::remove_dir(&path).unwrap();std::fs::write(&path,original).unwrap();
    }

    #[test]
    fn reviewed_outbox_unknown_is_immutable_and_original_receipt_removes_only_the_head() {
        let state=enabled_state("secret");let store=temp_store("reviewed-outbox");std::fs::create_dir_all(store.dir()).unwrap();state.set_persist_dir(store.dir());
        let (a, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","A",&[],Some("delivery-A")).unwrap();
        let (b, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","B",&[],Some("delivery-B")).unwrap();
        let calls=Arc::new(Mutex::new(Vec::new()));let sent=calls.clone();let observed=state.clone();
        let file=store.dir().join(OUTBOX_FILE);let known=Arc::new(Mutex::new(HashMap::new()));
        let host=ReviewedOutboxHost{known:known.clone(),send:Box::new(move|text,delivery|{
            let disk:Value=serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            assert_eq!(disk["chatgpt-test"][0]["status"],"sending","write-ahead status must precede the host submission");
            assert_eq!(disk["chatgpt-test"][0]["deliveryId"],delivery);
            sent.lock().unwrap().push((text.to_owned(),delivery.to_owned()));
            assert!(!observed.hold_outbox("chatgpt-test",delivery));
            if text=="A"{Err("[delivery_unknown] fixture lost receipt".into())}else{Ok(json!(true))}
        })};
        assert!(!state.flush_outbox("chatgpt-test",&host));
        assert!(state.update_outbox("chatgpt-test",&a,"changed A").is_err());assert!(!state.hold_outbox("chatgpt-test",&a));
        for _ in 0..3{assert!(!state.flush_outbox("chatgpt-test",&host));}
        assert_eq!(calls.lock().unwrap().len(),1,"unknown cannot POST again or bypass A with B");
        let item=state.outbox_delivery("chatgpt-test",&a).unwrap();assert_eq!(item.status,"unknown");assert_eq!(item.text,"A");assert_eq!(item.delivery_id,"delivery-A");
        known.lock().unwrap().insert("delivery-A".into(),json!({"ok":true,"accepted":true,"requestId":"delivery-A"}));
        let receipt=host.reply_delivery_status("chatgpt-test","delivery-A").unwrap();assert!(state.observe_delivery_status("chatgpt-test","delivery-A",&receipt));
        assert_eq!(state.inner.lock().unwrap().outbox["chatgpt-test"][0].id,b);
        assert!(state.flush_outbox("chatgpt-test",&host));assert_eq!(state.outbox_len("chatgpt-test"),0);
        assert_eq!(*calls.lock().unwrap(),[("A".to_owned(),"delivery-A".to_owned()),("B".to_owned(),"delivery-B".to_owned())]);
    }

    #[test]
    fn reviewed_outbox_restart_preserves_unknown_and_edit_retires_only_old_delivery() {
        let store=temp_store("reviewed-outbox-restart");std::fs::create_dir_all(store.dir()).unwrap();let state=enabled_state("secret");state.set_persist_dir(store.dir());
        let (a, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","A",&[],Some("delivery-A")).unwrap();
        let (b, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","B",&[],Some("delivery-B")).unwrap();
        {let mut inner=state.inner.lock().unwrap();inner.outbox.get_mut("chatgpt-test").unwrap()[0].status="sending".into();assert!(persist_outbox(&inner));}
        let restored=enabled_state("secret");restored.set_persist_dir(store.dir());
        assert_eq!(restored.outbox_delivery("chatgpt-test",&a).unwrap().status,"unknown");
        assert!(restored.update_outbox("chatgpt-test",&a,"unsafe edit").is_err());assert!(!restored.hold_outbox("chatgpt-test",&a));
        assert!(restored.update_outbox("chatgpt-test",&b,"B edited").unwrap());
        let edited=restored.outbox_delivery("chatgpt-test",&b).unwrap();assert_eq!(edited.id,b);assert_ne!(edited.delivery_id,"delivery-B");assert_eq!(edited.text,"B edited");
        assert_eq!(restored.retired_delivery("chatgpt-test","delivery-B").as_deref(),Some("superseded"));
        assert!(restored.remove_outbox("chatgpt-test",&a));restored.drop_outbox(&["chatgpt-test".into()]);
        let last=enabled_state("secret");last.set_persist_dir(store.dir());assert!(!last.has_outbox());
        assert_eq!(last.retired_delivery("chatgpt-test","delivery-A").as_deref(),Some("cancelled"));
        assert_eq!(last.retired_delivery("chatgpt-test","delivery-B").as_deref(),Some("superseded"));
    }

    #[test]
    fn reviewed_outbox_durable_user_mutations_report_write_failure_and_keep_restart_truth() {
        for operation in ["remove","update","hold","release"] {
            let store=temp_store(&format!("reviewed-write-failure-{operation}"));
            std::fs::create_dir_all(store.dir()).unwrap();
            let state=enabled_state("secret");state.set_persist_dir(store.dir());
            let (id, ..)=state.enqueue_outbox_with_delivery("chatgpt-test","ORIGINAL",&[],Some("original-delivery")).unwrap();
            if operation=="release"{assert!(state.hold_outbox("chatgpt-test",&id));}
            let path=store.dir().join(OUTBOX_FILE);let before=std::fs::read(&path).unwrap();
            let blocked=path.with_extension("json.tmp");std::fs::create_dir(&blocked).unwrap();
            let host:Arc<dyn MobileHost>=Arc::new(ReviewedOutboxHost{known:Arc::new(Mutex::new(HashMap::new())),send:Box::new(|_,_|panic!("a user queue mutation cannot submit"))});
            let mut req=request("POST",&format!("/api/outbox/{operation}"),"k=secret");req.body=json!({"sessionId":"chatgpt-test","id":id,"text":"CHANGED"}).to_string();
            match dispatch(&state,&host,&req,Transport::Local) {
                Dispatch::Response(response)=>{assert_eq!(response.status,500,"{operation} must not acknowledge a mutation that did not persist");let body:Value=serde_json::from_slice(&response.body).unwrap();assert_eq!(body["ok"],false);assert!(body["error"].as_str().unwrap().starts_with("outbox_persist_failed:"));},
                Dispatch::Sse{..}=>panic!("queue mutation cannot be SSE"),
            }
            assert_eq!(std::fs::read(&path).unwrap(),before,"failed {operation} cannot change persisted truth");
            let item=state.outbox_delivery("chatgpt-test",&id).unwrap();assert_eq!(item.text,"ORIGINAL");assert_eq!(item.delivery_id,"original-delivery");
            assert_eq!(state.inner.lock().unwrap().outbox_hold.get("chatgpt-test").is_some(),operation=="release");
            std::fs::remove_dir(blocked).unwrap();let restored=enabled_state("secret");restored.set_persist_dir(store.dir());
            assert_eq!(restored.outbox_delivery("chatgpt-test",&id).unwrap().text,"ORIGINAL");
            assert_eq!(restored.inner.lock().unwrap().outbox_hold.get("chatgpt-test").is_some(),operation=="release");
        }
        let store=temp_store("reviewed-enqueue-write-failure");std::fs::create_dir_all(store.dir()).unwrap();let state=enabled_state("secret");state.set_persist_dir(store.dir());
        let blocked=store.dir().join(OUTBOX_FILE).with_extension("json.tmp");std::fs::create_dir(&blocked).unwrap();
        assert!(state.enqueue_outbox_with_delivery("chatgpt-test","UNSAVED",&[],Some("unsaved-delivery")).is_err());
        assert_eq!(state.outbox_len("chatgpt-test"),0);std::fs::remove_dir(blocked).unwrap();
        let restored=enabled_state("secret");restored.set_persist_dir(store.dir());assert!(!restored.has_outbox());
        for operation in ["drop","disable"] {
            let store=temp_store(&format!("reviewed-{operation}-write-failure"));std::fs::create_dir_all(store.dir()).unwrap();let state=enabled_state("secret");state.set_persist_dir(store.dir());
            state.enqueue_outbox_with_delivery("chatgpt-test","RETAINED",&[],Some("retained-delivery")).unwrap();
            let blocked=store.dir().join(OUTBOX_FILE).with_extension("json.tmp");std::fs::create_dir(&blocked).unwrap();
            if operation=="drop"{assert!(state.drop_outbox_checked(&["chatgpt-test".into()]).is_err());}
            else{assert!(state.configure_checked(false,"secret".into()).is_err());}
            assert_eq!(state.outbox_len("chatgpt-test"),1,"{operation} cannot acknowledge a non-durable cancellation");
            std::fs::remove_dir(blocked).unwrap();let restored=enabled_state("secret");restored.set_persist_dir(store.dir());
            assert_eq!(restored.outbox_delivery("chatgpt-test","retained-delivery").unwrap().text,"RETAINED");
        }
        let store=temp_store("reviewed-disabled-boot-outbox");std::fs::create_dir_all(store.dir()).unwrap();let seed=enabled_state("secret");seed.set_persist_dir(store.dir());
        seed.enqueue_outbox_with_delivery("chatgpt-test","OFFLINE_RETAINED",&[],Some("offline-retained")).unwrap();
        let disabled=MobileState::default();disabled.set_persist_dir(store.dir());
        let blocked=store.dir().join(OUTBOX_FILE).with_extension("json.tmp");std::fs::create_dir(&blocked).unwrap();
        assert!(disabled.configure_checked(false,"secret".into()).is_err());assert_eq!(disabled.outbox_len("chatgpt-test"),1);
        let calls=Arc::new(AtomicU64::new(0));let sent=calls.clone();
        let host=ChatgptOutboxHost{send:Box::new(move|_,_|{sent.fetch_add(1,Ordering::SeqCst);Ok(json!(true))})};
        assert!(!disabled.flush_outbox("chatgpt-test",&host));assert_eq!(calls.load(Ordering::SeqCst),0,"a disabled startup cannot deliver a cancellation that failed to persist");
        std::fs::remove_dir(blocked).unwrap();disabled.configure_checked(true,"secret".into()).unwrap();
        assert!(disabled.flush_outbox("chatgpt-test",&host));assert_eq!(calls.load(Ordering::SeqCst),1,"ordinary enabled queues must still deliver");
    }

    impl MobileHost for ChatgptOutboxHost {
        fn state_json(&self, _: Option<&str>) -> Value { json!({}) }
        fn reply(&self, id: &str, text: &str) -> Result<Value, String> { (self.send)(id, text) }
        fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { Ok(json!({})) }
        fn mirror_unsubscribe(&self, _: &str, _: &str) {}
        fn mirror_snapshot(&self, _: &str) -> Value { json!({}) }
    }

    #[test]
    fn chatgpt_offline_outboxes_resume_across_sessions_in_order_and_respect_holds() {
        use std::sync::atomic::AtomicBool;
        let store = temp_store("chatgpt-offline-outbox");
        let state = enabled_state("secret");
        for id in ["mcp-123-1", "chatgpt-offline", "grok-untouched"] {
            store.op_upsert_empty_session(id).unwrap();
            state.enqueue_outbox(id, "followup").unwrap();
        }
        store.mutate_sessions(|data| {
            data.sessions.iter_mut().find(|s| s.id == "mcp-123-1").unwrap()
                .extra.insert("platform".into(), json!("chatgpt"));
        }).unwrap();
        {
            let mut inner = state.inner.lock().unwrap();
            inner.outbox.get_mut("mcp-123-1").unwrap()[0].ts = 1;
            inner.outbox.get_mut("chatgpt-offline").unwrap()[0].ts = 2;
        }
        let busy = Arc::new(AtomicBool::new(true));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let busy_host = busy.clone();
        let sent_host = sent.clone();
        let host = ChatgptOutboxHost { send: Box::new(move |id, text| {
            if busy_host.swap(true, Ordering::SeqCst) { return Ok(json!(false)); }
            sent_host.lock().unwrap().push((id.to_owned(), text.to_owned()));
            Ok(json!(true))
        }) };
        assert!(!state.flush_chatgpt_outboxes(&store, &host));
        assert_eq!(state.outbox_len("mcp-123-1"), 1);
        busy.store(false, Ordering::SeqCst);
        assert!(state.flush_chatgpt_outboxes(&store, &host));
        assert_eq!(sent.lock().unwrap()[0].0, "mcp-123-1");
        assert_eq!(state.outbox_len("chatgpt-offline"), 1);
        let id = state.inner.lock().unwrap().outbox["chatgpt-offline"][0].id.clone();
        assert!(state.hold_outbox("chatgpt-offline", &id));
        busy.store(false, Ordering::SeqCst);
        assert!(!state.flush_chatgpt_outboxes(&store, &host));
        state.release_outbox("chatgpt-offline", &id);
        assert!(state.flush_chatgpt_outboxes(&store, &host));
        assert_eq!(sent.lock().unwrap().len(), 2);
        assert_eq!(state.outbox_len("grok-untouched"), 1);
    }

    #[test]
    fn chatgpt_outbox_flush_is_serial_and_keeps_inflight_head_durable() {
        let state = enabled_state("secret");
        let dir = std::env::temp_dir().join(format!("linger-chatgpt-outbox-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        state.set_persist_dir(&dir);
        state.enqueue_outbox("mcp-123-1", "first").unwrap();
        let concurrent = state.clone();
        let path = dir.join(OUTBOX_FILE);
        let host = ChatgptOutboxHost { send: Box::new(move |id, text| {
            assert_eq!(text, "first");
            let unexpected = ChatgptOutboxHost { send: Box::new(|_, _| panic!("concurrent send")) };
            assert!(!concurrent.flush_outbox(id, &unexpected));
            let sending_id = concurrent.inner.lock().unwrap().outbox[id][0].id.clone();
            assert!(!concurrent.hold_outbox(id, &sending_id));
            assert!(!concurrent.remove_outbox(id, &sending_id));
            assert!(concurrent.update_outbox(id, &sending_id, "changed too late").is_err());
            concurrent.enqueue_outbox(id, "second").unwrap();
            let persisted = load_outbox(&path);
            assert_eq!(persisted[id].iter().map(|q| q.text.as_str()).collect::<Vec<_>>(), ["first", "second"]);
            Ok(json!(false))
        }) };
        assert!(!state.flush_outbox("mcp-123-1", &host));
        assert_eq!(state.outbox_len("mcp-123-1"), 2);
        let sent = ChatgptOutboxHost { send: Box::new(|_, text| {
            assert_eq!(text, "first");
            Ok(json!(true))
        }) };
        assert!(state.flush_outbox("mcp-123-1", &sent));
        assert_eq!(state.inner.lock().unwrap().outbox["mcp-123-1"][0].text, "second");
    }

    #[test]
    fn chatgpt_failed_inflight_send_does_not_restore_a_deleted_queue() {
        let state = enabled_state("secret");
        state.enqueue_outbox("mcp-123-1", "followup").unwrap();
        let deleting = state.clone();
        let host = ChatgptOutboxHost { send: Box::new(move |id, _| {
            deleting.drop_outbox(&[id.to_owned()]);
            Err("desktop unavailable".into())
        }) };
        assert!(!state.flush_outbox("mcp-123-1", &host));
        assert!(!state.has_outbox());
    }

    #[test]
    fn editing_the_outbox_head_holds_the_wait_dock_until_saved() {
        let store = temp_store("outbox-edit");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "先干活".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: wait.clone(),
            mirror: None,
        });
        let (id, _) = state.enqueue_outbox("s1", "原文").unwrap();
        assert!(state.hold_outbox("s1", &id));
        let (tx, rx) = mpsc::channel();
        wait.enqueue(
            wait_request("r-edit", "s1"),
            Some("client".into()),
            Some(tx),
        );
        assert!(
            !state.flush_outbox("s1", host.as_ref()),
            "改着队首时不对接进等待"
        );
        assert_eq!(state.outbox_len("s1"), 1);
        assert!(wait.has_pending_for_session("s1"));
        assert!(state.update_outbox("s1", &id, "改过的对接").unwrap());
        assert!(state.flush_outbox("s1", host.as_ref()), "保存后对接出去");
        let frame = rx.recv().expect("bridge resolve frame").to_frame();
        assert_eq!(frame["payload"]["text"], "改过的对接");
        assert_eq!(state.outbox_len("s1"), 0);
        assert!(state.update_outbox("s1", &id, "没了").unwrap() == false);
        assert!(state.update_outbox("s1", "x", "  ").is_err());
    }

    /// 记录「停止」调用的宿主：真实宿主要经补丁与 Cursor 说话，测试只验路由与语义。
    struct StoppingHost {
        inner: DirectHost,
        stopped: Mutex<Vec<String>>,
    }

    impl MobileHost for StoppingHost {
        fn state_json(&self, view: Option<&str>) -> Value {
            self.inner.state_json(view)
        }
        fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
            self.inner.reply(session_id, text)
        }
        fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
            self.inner.mirror_subscribe(tag, composer_id)
        }
        fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
            self.inner.mirror_unsubscribe(tag, composer_id)
        }
        fn mirror_snapshot(&self, composer_id: &str) -> Value {
            self.inner.mirror_snapshot(composer_id)
        }
        fn stop(&self, session_id: &str, _turn: Option<&str>) -> Result<Value, String> {
            if session_id == "idle" {
                return Err("这个会话没有正在进行的回复".into());
            }
            self.stopped.lock().unwrap().push(session_id.to_string());
            Ok(json!({ "ok": true, "clientId": "win-1", "composerId": session_id }))
        }
        fn stop_many(&self, ids: &[String], _turns: Option<&serde_json::Map<String, Value>>) -> Result<Value, String> {
            let busy: std::collections::HashSet<String> =
                self.inner.wait.busy_session_ids().into_iter().collect();
            let targets: Vec<String> = if ids.is_empty() {
                self.inner.wait.busy_session_ids()
            } else {
                ids.iter()
                    .filter(|id| !id.is_empty() && busy.contains(*id))
                    .cloned()
                    .collect()
            };
            let mut stopped = Vec::new();
            let mut failed = Vec::new();
            for id in targets {
                match self.stop(&id, None) {
                    Ok(result) => stopped.push(json!({ "sessionId": id, "result": result })),
                    Err(error) => failed.push(json!({ "sessionId": id, "error": error })),
                }
            }
            Ok(json!({ "ok": true, "stopped": stopped, "failed": failed }))
        }
    }

    #[test]
    fn stop_is_routed_to_the_host_and_failures_come_back_as_502() {
        let store = temp_store("stop");
        let state = enabled_state("secret");
        let host = Arc::new(StoppingHost {
            inner: DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            },
            stopped: Mutex::new(Vec::new()),
        });
        let port = spawn_server(&state, Arc::clone(&host) as Arc<dyn MobileHost>);

        let (status, body) = http(
            port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionId": "busy" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["clientId"], "win-1");
        assert_eq!(host.stopped.lock().unwrap().as_slice(), ["busy"]);

        let (status, body) = http(
            port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionId": "idle" })),
        );
        assert_eq!(status, 502, "宿主说停不了 → 502 + 原因，前端原样提示");
        assert_eq!(body["ok"], false);
        assert!(body["error"].as_str().unwrap().contains("没有正在进行"));

        let (status, _) = http(port, "POST", "/api/stop?k=secret", Some(json!({})));
        assert_eq!(status, 400);

        // 默认宿主（DirectHost）不支持停止：路由仍在，返回 502 而不是 404。
        let plain = enabled_state("secret");
        let plain_port = spawn_server(
            &plain,
            Arc::new(DirectHost {
                store: temp_store("stop-plain"),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(
            plain_port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionId": "x" })),
        );
        assert_eq!(status, 502);
        assert!(body["error"].as_str().unwrap().contains("不支持"));
    }

    #[test]
    fn stop_many_is_routed_when_session_ids_present() {
        let store = temp_store("stop-many");
        let wait = WaitState::default();
        wait.enqueue(wait_request("r1", "busy"), None, None);
        let host = Arc::new(StoppingHost {
            inner: DirectHost {
                store,
                wait,
                mirror: None,
            },
            stopped: Mutex::new(Vec::new()),
        });
        let port = spawn_server(
            &enabled_state("secret"),
            Arc::clone(&host) as Arc<dyn MobileHost>,
        );

        let (status, body) = http(
            port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionIds": [] })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["stopped"].as_array().unwrap().len(), 1);
        assert_eq!(body["stopped"][0]["sessionId"], "busy");
        assert_eq!(host.stopped.lock().unwrap().as_slice(), ["busy"]);

        host.stopped.lock().unwrap().clear();
        let (status, body) = http(
            port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionIds": ["idle", "busy"] })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["stopped"].as_array().unwrap().len(), 1);
        assert_eq!(body["failed"].as_array().unwrap().len(), 0);
        assert_eq!(host.stopped.lock().unwrap().as_slice(), ["busy"]);

        let (status, body) = http(
            port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionIds": ["idle-only"] })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["stopped"].as_array().unwrap().len(), 0);

        let plain = enabled_state("secret");
        let plain_port = spawn_server(
            &plain,
            Arc::new(DirectHost {
                store: temp_store("stop-many-plain"),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(
            plain_port,
            "POST",
            "/api/stop?k=secret",
            Some(json!({ "sessionIds": [] })),
        );
        assert_eq!(status, 502);
        assert!(body["error"].as_str().unwrap().contains("不支持"));
    }

    #[test]
    fn deleting_sessions_from_the_phone_recycles_them_and_cancels_their_waits() {
        let store = temp_store("delete");
        let wait = WaitState::default();
        for id in ["s1", "s2", "s3"] {
            store
                .op_append_message(id, "assistant".into(), format!("{id} 的消息"), true)
                .unwrap();
        }
        // s1 名下挂一条等待：删会话必须连它一起撤，对面的 MCP 调用要收到 Cancel 而不是一直挂着。
        let (tx, rx) = mpsc::channel::<crate::wait::BridgeReply>();
        wait.enqueue(wait_request("r1", "s1"), None, Some(tx));
        assert!(wait.has_pending_for_session("s1"));

        let state = enabled_state("secret");
        // s2 排着一条手机消息：会话删了队列要跟着清。
        state.enqueue_outbox("s2", "排着的话").unwrap();
        assert_eq!(state.outbox_len("s2"), 1);
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: Arc::clone(&store),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        // 重复的 s1 与不存在的 ghost 混在里面：去重后 3 个，删掉 2 个，1 个 missing。
        let (status, body) = http(
            port,
            "POST",
            "/api/sessions/delete?k=secret",
            Some(json!({ "sessionIds": ["s1", " s2 ", "ghost", "s1", ""] })),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["deleted"], 2);
        assert_eq!(body["missing"], 1);
        assert_eq!(body["deletedIds"], json!(["s1", "s2"]));

        let (alive, recycled) = store.read(|d| {
            (
                d.sessions
                    .sessions
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
                d.sessions
                    .deleted_sessions
                    .iter()
                    .map(|e| e.session.id.clone())
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(alive, ["s3"], "只剩没删的那条");
        assert!(
            recycled.contains(&"s1".to_string()) && recycled.contains(&"s2".to_string()),
            "进了回收站：{recycled:?}"
        );
        assert!(!wait.has_pending_for_session("s1"), "等待被撤掉");
        assert!(
            matches!(rx.try_recv(), Ok(crate::wait::BridgeReply::Cancel { ref session_id, .. }) if session_id == "s1"),
            "对面收到 Cancel"
        );
        assert_eq!(state.outbox_len("s2"), 0, "手机排的队跟着会话清掉");

        // 帧里也没了。
        let (_, frame) = http(port, "GET", "/api/state?k=secret", None);
        let ids: Vec<&str> = frame["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["s3"]);
        assert!(frame["outboxCounts"].get("s2").is_none());
    }

    #[test]
    fn mixed_session_list_phone_can_restore_exact_ids_under_authentication() {
        let store = temp_store("trash-api");
        let id = "restore-precise-session";
        store.op_append_message(id, "assistant".into(), "Keep the transcript".into(), true).unwrap();
        store.op_delete_session(id).unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::new(DirectHost {
            store: Arc::clone(&store), wait: WaitState::default(), mirror: None,
        }));
        assert_eq!(http(port, "GET", "/api/sessions/trash", None).0, 401);
        assert_eq!(http(port, "POST", "/api/sessions/restore", Some(json!({"sessionId": id}))).0, 401);
        let (status, trash) = http(port, "GET", "/api/sessions/trash?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(trash["sessions"][0]["id"], id);
        assert!(trash["sessions"][0].get("messages").is_none());
        let restore = |session: &str| http(port, "POST", "/api/sessions/restore?k=secret", Some(json!({"sessionId":session}))).1;
        assert_eq!(restore("precise-session")["restored"], false);
        assert_eq!(restore(id)["restored"], true);
        assert_eq!(restore(id)["restored"], false);
        let (_, links) = http(port, "POST", "/api/sessions/links?k=secret", Some(json!({"ids":[id]})));
        assert_eq!(links[id]["status"], "active");
        assert_eq!(store.read(|data| data.sessions.sessions[0].messages[0].body.clone()), "Keep the transcript");
    }

    #[test]
    fn delete_sessions_route_rejects_an_empty_id_list() {
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: temp_store("delete-empty"),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        for body in [
            json!({}),
            json!({ "sessionIds": [] }),
            json!({ "sessionIds": ["  ", ""] }),
            json!({ "sessionIds": "s1" }),
        ] {
            let (status, out) = http(
                port,
                "POST",
                "/api/sessions/delete?k=secret",
                Some(body.clone()),
            );
            assert_eq!(status, 400, "{body} → {out}");
            assert_eq!(out["ok"], false);
        }
        assert_eq!(
            http(
                port,
                "POST",
                "/api/sessions/delete",
                Some(json!({ "sessionIds": ["s1"] }))
            )
            .0,
            401,
            "没带 token"
        );
    }

    #[test]
    fn composing_from_the_phone_seeds_a_session_that_the_agents_first_wait_will_land_on() {
        let store = temp_store("compose-seed");
        let wait = WaitState::default();
        assert!(seed_composed_session(
            &store,
            &wait,
            "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
            "  帮我把登录页改成深色\n第二行不进标题  ",
            &[],
            Some("C:/w/hellome"),
        )
        .unwrap());

        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0")
                .cloned()
                .expect("预建的会话")
        });
        assert_eq!(session.title, "帮我把登录页改成深色", "标题 = 首句首行");
        assert!(
            session.title_provisional,
            "只是占位，等 agent 第一条等待的 title 来顶掉"
        );
        assert_eq!(
            session.seed_pending_since, None,
            "手机新建是用户主动动作，不进空闲回收"
        );
        assert_eq!(
            session.workspace.as_deref(),
            Some("C:/w/hellome"),
            "项目章来自窗口的工作区"
        );
        assert_eq!(
            session.workspace_source.as_deref(),
            Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, "user");
        // 一提交就是「回复中」：手机列表立刻有状态、镜像入口可用（composerId = 会话 id）。
        let snap = wait.snapshot(None);
        let status = &snap["sessionRuntimeStatuses"]["0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"];
        assert_eq!(status["status"], "replying");
        assert_eq!(status["composerId"], "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0");

        // 之后 agent 的第一条等待落到同一会话：消息接在用户那句后面，状态回到等待。
        wait.enqueue(
            wait_request("r1", "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"),
            None,
            None,
        );
        store
            .op_append_message(
                "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
                "assistant".into(),
                "改好了".into(),
                true,
            )
            .unwrap();
        let count = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0")
                .map(|s| s.messages.len())
        });
        assert_eq!(count, Some(2));
        assert_eq!(
            wait.snapshot(None)["sessionRuntimeStatuses"]["0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"]
                ["status"],
            "waitingUser"
        );

        assert_eq!(compose_title(""), "新会话");
        let long = "一".repeat(45);
        assert_eq!(compose_title(&long).chars().count(), 41, "40 个字 + 省略号");
    }

    #[test]
    fn seeding_with_images_embeds_them_in_the_user_body() {
        let store = temp_store("compose-seed-images");
        let wait = WaitState::default();
        let id = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_composed_session(
            &store,
            &wait,
            id,
            "看这张",
            &[json!({ "data": "QUJD" })],
            None,
        )
        .unwrap());
        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .expect("预建的会话")
        });
        assert_eq!(session.messages.len(), 1);
        assert_eq!(
            session.messages[0].body,
            "![image](data:image/png;base64,QUJD)\n\n看这张"
        );
    }

    /// 手机 `composer.create` 返回与 Cursor 对话流首帧谁先到不确定，两边都想预建同一条：
    /// 第二次必须是空操作，否则用户那句会被追加两遍。
    #[test]
    fn seeding_twice_does_not_duplicate_the_users_line() {
        let store = temp_store("compose-seed-twice");
        let wait = WaitState::default();
        let id = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(seed_composed_session(
            &store,
            &wait,
            id,
            "帮我改登录页",
            &[],
            Some("C:/w/hellome")
        )
        .unwrap());
        assert!(!seed_composed_session(&store, &wait, id, "帮我改登录页", &[], None).unwrap());
        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap()
        });
        assert_eq!(session.messages.len(), 1);
        assert_eq!(
            session.workspace.as_deref(),
            Some("C:/w/hellome"),
            "第二次不动已经盖好的章"
        );

        // 用户删进回收站的会话也不重建——等下一条等待再说。
        assert!(store.op_delete_session(id).unwrap());
        assert!(!seed_composed_session(&store, &wait, id, "帮我改登录页", &[], None).unwrap());
        assert!(store.read(|d| d.sessions.sessions.iter().all(|s| s.id != id)));
    }

    /// 组头加号：空草稿没有用户气泡，权威章进组，已认识的 id 不重复建。
    #[test]
    fn a_draft_session_has_no_user_bubble_and_an_authoritative_stamp() {
        let store = temp_store("draft-seed");
        let id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        assert!(seed_draft_session(&store, id, Some("C:/w/hellome")).unwrap());
        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap()
        });
        assert!(session.messages.is_empty(), "空草稿不能造一句假提问");
        assert_eq!(session.title, "新会话");
        assert!(session.title_provisional);
        assert_eq!(session.workspace.as_deref(), Some("C:/w/hellome"));
        assert_eq!(
            session.workspace_source.as_deref(),
            Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        assert!(session.seed_pending_since.is_some());
        assert_eq!(
            store
                .read(|d| d.sessions.active_session_id.clone())
                .as_deref(),
            Some(id)
        );
        assert!(!seed_draft_session(&store, id, Some("C:/w/other")).unwrap());
        let again = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap()
        });
        assert_eq!(again.workspace.as_deref(), Some("C:/w/hellome"));
        assert!(again.messages.is_empty());
    }

    /// glass 实体化的项目常常没有 `.cursor/`、也不在 Cursor 最近工作区：`verify` 会失败，
    /// 但用户点名的真实目录仍要盖权威章，否则手机列表进「未归类」。
    #[test]
    fn a_selected_folder_without_dot_cursor_still_gets_an_authoritative_stamp() {
        let dir = temp_dir("compose-no-cursor");
        assert!(
            crate::commands::verify_workspace_path(dir.to_str().unwrap()).is_none(),
            "verify 应失败：没 .cursor、也不在 recent"
        );
        let selected = compose_selected_workspace_path(dir.to_str());
        let normalized = crate::commands::normalize_path(&dir);
        assert_eq!(selected.as_deref(), Some(normalized.as_str()));
        let workspace = compose_stamp_workspace("not-a-real-composer-id", selected.as_deref());
        let store = temp_store("compose-no-cursor-stamp");
        let wait = WaitState::default();
        let id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        assert!(
            seed_composed_session(&store, &wait, id, "你好", &[], workspace.as_deref()).unwrap()
        );
        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap()
        });
        assert_eq!(session.workspace.as_deref(), selected.as_deref());
        assert_eq!(
            session.workspace_source.as_deref(),
            Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        assert_eq!(session_meta(&session)["workspaceSource"], "authoritative");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 没装规则就先写入再 create；写失败整单停、create 一次都不跑。
    #[test]
    fn compose_writes_the_linger_rule_before_create_and_skips_create_if_write_fails() {
        let dir = temp_dir("compose-write-rule");
        let mut created = 0usize;
        let (got, selected, wrote) = compose_after_ensuring_rule(dir.to_str(), || {
            created += 1;
            assert!(
                crate::commands::rule_is_installed(dir.to_str().unwrap()),
                "create 时规则已经在盘上"
            );
            Ok("cid")
        })
        .unwrap();
        assert_eq!(got, "cid");
        assert_eq!(created, 1);
        assert!(wrote);
        assert!(selected.is_some());
        let (_, _, wrote_again) = compose_after_ensuring_rule(dir.to_str(), || Ok("cid2")).unwrap();
        assert!(!wrote_again, "已装就不再写");

        let blocked = temp_dir("compose-write-fail");
        std::fs::write(blocked.join(".cursor"), "not-a-dir").unwrap();
        let mut created_fail = 0usize;
        let err = compose_after_ensuring_rule(blocked.to_str(), || {
            created_fail += 1;
            Ok("should-not")
        });
        assert!(err.is_err(), "`.cursor` 是文件时写入失败");
        assert_eq!(created_fail, 0, "写失败不得 create");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&blocked);
    }

    /// 发给 Cursor 的是原话 + 空行 + 短指令；预建入参即使是拼好的整段，落盘也只留原话。
    #[test]
    fn compose_cursor_text_keeps_the_users_words_first_and_does_not_seed_the_hint() {
        let cursor = compose_cursor_text("你好");
        assert!(cursor.starts_with("你好\n\n"), "{cursor}");
        assert!(
            cursor.contains(COMPOSE_WAIT_HINT),
            "指令必须整句跟上：{cursor}"
        );
        assert_eq!(compose_title(&cursor), "你好", "标题仍取用户首行");
        assert_eq!(compose_title("你好"), "你好");
        assert_eq!(strip_compose_wait_hint(&cursor), "你好");
        assert_eq!(strip_compose_wait_hint(COMPOSE_WAIT_HINT), "");
        let mid = format!("先说{COMPOSE_WAIT_HINT}再说");
        assert_eq!(strip_compose_wait_hint(&mid), mid, "指令不在末尾就不动");

        let store = temp_store("compose-cursor-text");
        let wait = WaitState::default();
        let id = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
        assert!(seed_composed_session(&store, &wait, id, &cursor, &[], None).unwrap());
        let session = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .unwrap()
        });
        assert_eq!(session.messages[0].body, "你好", "预建剥掉对话流带回的指令");
        assert_eq!(session.title, "你好");
        assert!(!session.messages[0].body.contains("wait_for_user_input"));
        assert!(
            !seed_composed_session(&store, &wait, id, &cursor, &[], None).unwrap(),
            "同一条再 seed 仍是空操作"
        );
        assert_eq!(
            store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.messages.len())
                    .unwrap()
            }),
            1
        );

        assert_eq!(compose_title("   \n\n  "), "新会话");
        let blank = compose_cursor_text("   \n\n  ");
        assert_eq!(blank, COMPOSE_WAIT_HINT, "纯空白不把空行送给 Cursor");
        assert_eq!(compose_title(&blank), compose_title(COMPOSE_WAIT_HINT));
    }

    /// 记录「新建」入参的宿主：真实宿主要经补丁与 Cursor 说话，测试只验路由、参数解析与形状。
    struct ComposingHost {
        inner: DirectHost,
        composed: Mutex<Vec<ComposeRequest>>,
        group_workspaces: Mutex<Vec<String>>,
        group_clients: Mutex<Vec<String>>,
    }

    impl MobileHost for ComposingHost {
        fn state_json(&self, view: Option<&str>) -> Value {
            self.inner.state_json(view)
        }
        fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
            self.inner.reply(session_id, text)
        }
        fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
            self.inner.mirror_subscribe(tag, composer_id)
        }
        fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
            self.inner.mirror_unsubscribe(tag, composer_id)
        }
        fn mirror_snapshot(&self, composer_id: &str) -> Value {
            self.inner.mirror_snapshot(composer_id)
        }
        fn clients(&self) -> Vec<Value> {
            vec![
                json!({ "clientId": "win-1", "title": "hellome - Cursor", "workspacePaths": ["C:/w/hellome"], "focused": true }),
            ]
        }
        fn models(&self, client_id: &str) -> Value {
            json!({
                "models": [{ "name": "gpt-5", "label": "GPT-5" }],
                "clientId": client_id,
                "reason": "",
                "last": { "composerId": "cmp-last", "modelName": "gpt-5", "maxMode": true,
                          "params": [{ "id": "effort", "value": "high" }] },
            })
        }
        fn compose(&self, request: &ComposeRequest) -> Result<Value, String> {
            if request.client_id == "offline" {
                return Err("选中的 Cursor 窗口不在线了".into());
            }
            self.composed.lock().unwrap().push(request.clone());
            Ok(
                json!({ "ok": true, "composerId": "cmp-new", "sessionId": "cmp-new", "clientId": request.client_id }),
            )
        }
        fn create_cursor_group_session(
            &self,
            workspace: &str,
            client_id: Option<&str>,
        ) -> Result<Value, String> {
            self.group_workspaces.lock().unwrap().push(workspace.to_string());
            self.group_clients
                .lock()
                .unwrap()
                .push(client_id.unwrap_or("").to_string());
            Ok(json!({
                "ok": true,
                "sessionId": "draft-1",
                "composerId": "draft-1",
                "clientId": "win-1",
            }))
        }
    }

    #[test]
    fn compose_routes_clients_models_and_new_sessions_through_the_host() {
        let state = enabled_state("secret");
        let host = Arc::new(ComposingHost {
            inner: DirectHost {
                store: temp_store("compose-routes"),
                wait: WaitState::default(),
                mirror: None,
            },
            composed: Mutex::new(Vec::new()),
            group_workspaces: Mutex::new(Vec::new()),
            group_clients: Mutex::new(Vec::new()),
        });
        let port = spawn_server(&state, Arc::clone(&host) as Arc<dyn MobileHost>);

        let (status, body) = http(port, "GET", "/api/clients?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(body["clients"][0]["clientId"], "win-1");

        let (_, body) = http(port, "GET", "/api/models?k=secret&client=win-1", None);
        assert_eq!(body["models"][0]["name"], "gpt-5");
        assert_eq!(body["clientId"], "win-1");
        assert_eq!(
            body["last"]["modelName"], "gpt-5",
            "窗口最近一个对话的配置随清单一起给"
        );
        assert_eq!(body["last"]["params"][0]["id"], "effort");

        let (status, body) = http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({
                "clientId": "win-1", "text": "  新需求  ", "model": "gpt-5", "maxMode": true,
                // 旋钮取值：合法的两条透传；值不是字符串 / 没 id 的丢掉，别让 Cursor 整组判无效。
                "modelParams": [
                    { "id": "effort", "value": "high" },
                    { "id": " fast ", "value": "true" },
                    { "id": "thinking", "value": true },
                    { "value": "x" },
                    "junk"
                ]
            })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        assert_eq!(body["sessionId"], "cmp-new");
        assert_eq!(
            host.composed.lock().unwrap().as_slice(),
            [ComposeRequest {
                client_id: "win-1".into(),
                text: "新需求".into(),
                model: "gpt-5".into(),
                max_mode: true,
                model_params: vec![
                    ("effort".into(), "high".into()),
                    ("fast".into(), "true".into())
                ],
                mode: "agent".into(),
                images: vec![],
            }],
            "入参去空白、模型与 Max 档原样透传、参数只留 {{id:string, value:string}}"
        );

        // 不指定模型：model 为空串，参数为空。
        http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1", "text": "随便" })),
        );
        assert_eq!(host.composed.lock().unwrap()[1].model, "");
        assert!(!host.composed.lock().unwrap()[1].max_mode);
        assert!(host.composed.lock().unwrap()[1].model_params.is_empty());
        assert_eq!(host.composed.lock().unwrap()[1].mode, "agent");

        http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1", "text": "用 Plan", "mode": "plan" })),
        );
        assert_eq!(host.composed.lock().unwrap()[2].mode, "plan");
        http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1", "text": "用 Ask", "mode": "ask" })),
        );
        assert_eq!(
            host.composed.lock().unwrap()[3].mode,
            "agent",
            "ask 不是合法 unifiedMode，与桌面同一函数回落 agent"
        );

        // glass 窗口里的一个项目：目标 id 带 `::`，路由原样透传给宿主（拆开是 bridge 的事）；
        // 模型清单的 `client=` 同样原样带过去。
        http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1::ws-a", "text": "去项目 A" })),
        );
        assert_eq!(host.composed.lock().unwrap()[4].client_id, "win-1::ws-a");

        let (status, body) = http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({
                "clientId": "win-1",
                "text": "  ",
                "images": [{ "name": "a.png", "mimeType": "image/png", "data": "aaaa" }]
            })),
        );
        assert_eq!(status, 200, "只发图片也能建：{body}");
        assert_eq!(host.composed.lock().unwrap()[5].text, "");
        assert_eq!(host.composed.lock().unwrap()[5].images[0]["name"], "a.png");
        assert_eq!(
            host.composed.lock().unwrap()[5].images[0]["mimeType"],
            "image/png"
        );
        let (status, body) = http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1", "text": "看图", "images": "nope" })),
        );
        assert_eq!(status, 400, "图片不是数组要拒绝：{body}");
        let (_, body) = http(
            port,
            "GET",
            "/api/models?k=secret&client=win-1%3A%3Aws-a",
            None,
        );
        assert_eq!(body["clientId"], "win-1::ws-a");

        let (status, body) = http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "win-1", "text": "   " })),
        );
        assert_eq!(status, 400, "没正文不建");
        assert_eq!(body["ok"], false);
        let composed_before = host.composed.lock().unwrap().len();
        let (status, body) = http(
            port,
            "POST",
            "/api/cursor/group-session?k=secret",
            Some(json!({ "workspace": "  C:/w/hellome  " })),
        );
        assert_eq!(status, 200, "空草稿应建成：{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["sessionId"], "draft-1");
        assert_eq!(
            host.group_workspaces.lock().unwrap().as_slice(),
            ["C:/w/hellome"],
            "工作区去空白后交给宿主，不走 compose 提交"
        );
        assert_eq!(
            host.composed.lock().unwrap().len(),
            composed_before,
            "空草稿不能变成一次提交"
        );
        assert_eq!(host.group_clients.lock().unwrap().as_slice(), [""]);
        let (status, body) = http(
            port,
            "POST",
            "/api/cursor/group-session?k=secret",
            Some(json!({ "workspace": "C:/w/hellome", "clientId": "  win-2  " })),
        );
        assert_eq!(status, 200, "点名窗口的空草稿应建成：{body}");
        assert_eq!(
            host.group_clients.lock().unwrap().as_slice(),
            ["", "win-2"],
            "选中的窗口要交给宿主"
        );
        assert_eq!(
            host.group_workspaces.lock().unwrap().as_slice(),
            ["C:/w/hellome", "C:/w/hellome"],
        );
        assert_eq!(
            host.composed.lock().unwrap().len(),
            composed_before,
            "点名窗口的空草稿也不能变成一次提交"
        );
        let (status, body) = http(
            port,
            "POST",
            "/api/cursor/group-session?k=secret",
            Some(json!({ "workspace": "   " })),
        );
        assert_eq!(status, 400, "没有工作区不建：{body}");
        assert_eq!(body["ok"], false);
        let (status, body) = http(
            port,
            "POST",
            "/api/compose?k=secret",
            Some(json!({ "clientId": "offline", "text": "x" })),
        );
        assert_eq!(status, 502, "宿主说建不了 → 502 + 原因");
        assert!(body["error"].as_str().unwrap().contains("不在线"));

        // 默认宿主：窗口表空、模型表带原因、新建 502。
        let plain = enabled_state("secret");
        let plain_port = spawn_server(
            &plain,
            Arc::new(DirectHost {
                store: temp_store("compose-plain"),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        assert_eq!(
            http(plain_port, "GET", "/api/clients?k=secret", None).1["clients"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let plain_models = http(plain_port, "GET", "/api/models?k=secret", None).1;
        assert!(plain_models["reason"].as_str().unwrap().contains("不支持"));
        assert!(
            plain_models["last"].is_null(),
            "拿不到上一个会话的配置就是 null，不是缺键"
        );
        assert_eq!(
            http(
                plain_port,
                "POST",
                "/api/compose?k=secret",
                Some(json!({ "text": "x" }))
            )
            .0,
            400,
            "窗口必须明确指定，不退回随便挑一个"
        );
        assert_eq!(
            http(
                plain_port,
                "POST",
                "/api/compose?k=secret",
                Some(json!({ "clientId": "w", "text": "x" }))
            )
            .0,
            502
        );
    }

    struct GrokCreateHost {
        inner: DirectHost,
        created: Mutex<Vec<String>>,
        modes: Mutex<Vec<(String, String)>>,
        models: Mutex<Vec<(String, String, String)>>,
    }

    impl MobileHost for GrokCreateHost {
        fn grok_models(&self) -> Value {
            // Route tests use an explicit host catalog, independent of the local CLI cache.
            json!({"ok": true, "engine": "grok", "models": [{"id": "grok-4.7"}]})
        }
        fn state_json(&self, view: Option<&str>) -> Value {
            self.inner.state_json(view)
        }
        fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
            self.inner.reply(session_id, text)
        }
        fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
            self.inner.mirror_subscribe(tag, composer_id)
        }
        fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
            self.inner.mirror_unsubscribe(tag, composer_id)
        }
        fn mirror_snapshot(&self, composer_id: &str) -> Value {
            self.inner.mirror_snapshot(composer_id)
        }
        fn create_grok_cli_session(&self, cwd: &str, _model: &str) -> Result<Value, String> {
            self.created.lock().unwrap().push(cwd.to_string());
            Ok(json!({ "ok": true, "sessionId": "grok-test", "engine": "grok" }))
        }
        fn create_chatgpt_session(&self, cwd: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
            if model == "missing" { return Err("model unavailable".into()); }
            self.created.lock().unwrap().push(cwd.to_owned());
            self.models.lock().unwrap().push(("chatgpt-test".into(), model.into(), effort.into()));
            Ok(json!({"ok": true, "sessionId": "chatgpt-test", "engine": "chatgpt", "model": model,
                "effort": effort, "modelParams": params}))
        }
        fn chatgpt_models(&self) -> Result<Value, String> {
            Ok(json!({"ok": true, "engine": "chatgpt", "model": "Model A", "models": [{"id": "Model A"}]}))
        }
        fn kiro_models(&self) -> Value { json!({"ok":true,"engine":"kiro","models":[{"id":"kiro-model"}]}) }
        fn claude_models(&self) -> Value { json!({"ok":true,"engine":"claude","models":[{"id":"claude-model"}],"modes":[{"id":"agent-custom","name":"Agent Custom"}]}) }
        fn create_claude_session(&self, cwd: &str) -> Result<Value, String> {
            self.created.lock().unwrap().push(cwd.into());
            Ok(json!({"ok":true,"sessionId":"claude-test"}))
        }
        fn create_kiro_session(&self, cwd: &str, model: &str, effort: &str) -> Result<Value,String> {
            self.created.lock().unwrap().push(cwd.into());
            self.models.lock().unwrap().push(("kiro-test".into(),model.into(),effort.into()));
            Ok(json!({"ok":true,"sessionId":"kiro-test"}))
        }
        fn set_mode(&self, session_id: &str, mode: &str) -> Result<Value, String> {
            self.modes
                .lock()
                .unwrap()
                .push((session_id.to_string(), mode.to_string()));
            Ok(json!({ "ok": true, "mode": mode }))
        }
        fn set_session_model(
            &self,
            session_id: &str,
            model: &str,
            effort: &str,
            _max_mode: bool,
            _model_params: Option<&Value>,
        ) -> Result<Value, String> {
            self.models.lock().unwrap().push((
                session_id.to_string(),
                model.to_string(),
                effort.to_string(),
            ));
            Ok(json!({ "ok": true, "model": model, "effort": effort, "params":_model_params }))
        }
    }

    #[test]
    fn claude_mobile_compose_catalog_and_preferences_are_forwarded() {
        let host = Arc::new(GrokCreateHost {
            inner: DirectHost { store: temp_store("claude-compose-settings"), wait: WaitState::default(), mirror: None },
            created: Mutex::new(Vec::new()), modes: Mutex::new(Vec::new()), models: Mutex::new(Vec::new()),
        });
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::clone(&host) as Arc<dyn MobileHost>);
        assert_eq!(http(port,"GET","/api/claude/models",None).0,401);
        let (status,catalog) = http(port,"GET","/api/claude/models?k=secret",None);
        assert_eq!(status,200);
        assert_eq!(catalog["models"][0]["id"],"claude-model");
        assert_eq!(catalog["modes"][0]["id"],"agent-custom");
        assert_eq!(http(port,"POST","/api/claude/create?k=secret",Some(json!({"cwd":" "}))).0,400);
        let (status,created) = http(port,"POST","/api/claude/create?k=secret",Some(json!({
            "workspace":" C:/project ","model":" claude-model ","effort":" high ","mode":"agent-custom","modelParams":[{"id":"fast","value":"on"}]
        })));
        assert_eq!(status,200);
        assert_eq!(created["model"],"claude-model");
        assert_eq!(created["mode"],"agent-custom");
        assert_eq!(created["params"],json!([{"id":"fast","value":"on"}]));
        assert_eq!(host.created.lock().unwrap().as_slice(),["C:/project"]);
        assert_eq!(host.models.lock().unwrap().as_slice(),[("claude-test".into(),"claude-model".into(),"high".into())]);
        assert_eq!(host.modes.lock().unwrap().as_slice(),[("claude-test".into(),"agent-custom".into())]);
    }

    #[test]
    fn chatgpt_mobile_routes_validate_workspace_and_forward_model_selection() {
        let host = Arc::new(GrokCreateHost {
            inner: DirectHost { store: temp_store("chatgpt-create"), wait: WaitState::default(), mirror: None },
            created: Mutex::new(Vec::new()), modes: Mutex::new(Vec::new()), models: Mutex::new(Vec::new()),
        });
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::clone(&host) as Arc<dyn MobileHost>);
        assert_eq!(http(port, "GET", "/api/chatgpt/models", None).0, 401);
        let (status, catalog) = http(port, "GET", "/api/chatgpt/models?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(catalog["models"][0]["id"], "Model A");
        assert_eq!(http(port, "POST", "/api/chatgpt/create?k=secret", Some(json!({"cwd": " "}))).0, 400);
        let (status, created) = http(port, "POST", "/api/chatgpt/create?k=secret",
            Some(json!({"workspace": " C:/project ", "model": " Model A ", "effort": " high ",
                "modelParams": [{"id": "serviceTier", "value": "priority"}]})));
        assert_eq!(status, 200);
        assert_eq!(created["sessionId"], "chatgpt-test");
        assert_eq!(host.created.lock().unwrap().as_slice(), ["C:/project"]);
        assert_eq!(host.models.lock().unwrap()[0].1, "Model A");
        assert_eq!(host.models.lock().unwrap()[0].2, "high");
        assert_eq!(created["effort"], "high");
        assert_eq!(created["modelParams"][0]["value"], "priority");
        assert_eq!(http(port, "POST", "/api/chatgpt/create?k=secret",
            Some(json!({"cwd": "C:/project", "model": "missing"}))).0, 500);
        assert_eq!(host.created.lock().unwrap().len(), 1);
        assert_eq!(http(port,"GET","/api/kiro/models",None).0,401);
        let (status,catalog)=http(port,"GET","/api/kiro/models?k=secret",None);
        assert_eq!(status,200);assert_eq!(catalog["models"][0]["id"],"kiro-model");
        assert_eq!(http(port,"POST","/api/kiro/create?k=secret",Some(json!({"cwd":" "}))).0,400);
        let (status,created)=http(port,"POST","/api/kiro/create?k=secret",Some(json!({"workspace":" C:/project ","model":" kiro-model ","effort":" high "})));
        assert_eq!(status,200);assert_eq!(created["sessionId"],"kiro-test");
        assert_eq!(host.models.lock().unwrap().last().unwrap().1,"kiro-model");
        assert_eq!(host.models.lock().unwrap().last().unwrap().2,"high");
    }

    #[test]
    fn grok_create_route_requires_a_workspace_and_calls_the_host() {
        let host = Arc::new(GrokCreateHost {
            inner: DirectHost {
                store: temp_store("grok-create"),
                wait: WaitState::default(),
                mirror: None,
            },
            created: Mutex::new(Vec::new()),
            modes: Mutex::new(Vec::new()),
            models: Mutex::new(Vec::new()),
        });
        let state = enabled_state("secret");
        let port = spawn_server(&state, Arc::clone(&host) as Arc<dyn MobileHost>);

        let (status, body) = http(port, "POST", "/api/grok/create?k=secret", Some(json!({})));
        assert_eq!(status, 400);
        assert_eq!(body["error"], "缺少工作区路径");

        let (status, body) = http(
            port,
            "POST",
            "/api/grok/create?k=secret",
            Some(json!({ "cwd": "  " })),
        );
        assert_eq!(status, 400, "空白路径不能建会话");

        let (status, body) = http(
            port,
            "POST",
            "/api/grok/create?k=secret",
            Some(json!({ "workspace": " C:/lcc/workspace/linger " })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["sessionId"], "grok-test");
        assert_eq!(body["engine"], "grok");
        assert_eq!(
            host.created.lock().unwrap().as_slice(),
            ["C:/lcc/workspace/linger"]
        );
        assert!(host.modes.lock().unwrap().is_empty(), "没点模式就不写");
        assert!(host.models.lock().unwrap().is_empty(), "没点模型就不写");

        let (status, models) = http(port, "GET", "/api/grok/models?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(models["engine"], "grok");
        assert!(
            models["models"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty()),
            "新建会话要有一份模型清单"
        );

        let (status, body) = http(
            port,
            "POST",
            "/api/grok/create?k=secret",
            Some(json!({
                "cwd": "C:/w",
                "mode": "plan",
                "model": "grok-4.7",
                "effort": "low"
            })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["mode"], "plan");
        assert_eq!(body["model"], "grok-4.7");
        assert_eq!(body["effort"], "low");
        assert_eq!(
            host.modes.lock().unwrap().as_slice(),
            [("grok-test".into(), "plan".into())]
        );
        assert_eq!(
            host.models.lock().unwrap().as_slice(),
            [("grok-test".into(), "grok-4.7".into(), "low".into())]
        );

        let plain = Arc::new(DirectHost {
            store: temp_store("grok-create-plain"),
            wait: WaitState::default(),
            mirror: None,
        });
        let plain_port = spawn_server(&state, plain);
        let (status, body) = http(
            plain_port,
            "POST",
            "/api/grok/create?k=secret",
            Some(json!({ "cwd": "C:/w" })),
        );
        assert_eq!(status, 500);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or("")
                .contains("不支持新建 Grok"),
            "没接 Grok CLI 的宿主要拒绝，实际 {}",
            body
        );
    }

    struct ModeHost {
        inner: DirectHost,
        modes: Mutex<Vec<(String, String)>>,
        live: Value,
    }

    impl MobileHost for ModeHost {
        fn state_json(&self, view: Option<&str>) -> Value {
            self.inner.state_json(view)
        }
        fn reply(&self, session_id: &str, text: &str) -> Result<Value, String> {
            self.inner.reply(session_id, text)
        }
        fn mirror_subscribe(&self, tag: &str, composer_id: &str) -> Result<Value, String> {
            self.inner.mirror_subscribe(tag, composer_id)
        }
        fn mirror_unsubscribe(&self, tag: &str, composer_id: &str) {
            self.inner.mirror_unsubscribe(tag, composer_id)
        }
        fn mirror_snapshot(&self, composer_id: &str) -> Value {
            self.inner.mirror_snapshot(composer_id)
        }
        fn is_grok_session(&self, session_id: &str) -> bool {
            session_id == "mcp-9-9"
        }
        fn set_mode(&self, session_id: &str, mode: &str) -> Result<Value, String> {
            self.modes
                .lock()
                .unwrap()
                .push((session_id.to_string(), mode.to_string()));
            Ok(json!({ "ok": true, "unifiedMode": mode }))
        }
        fn composer_live(&self) -> Value {
            self.live.clone()
        }
        fn resolve_decision(&self, session: &str, request: &str, kind: &str, action: &str, answers: Option<&Value>) -> Result<Value,String> {
            if request == "stale" { return Err("决策已过期".into()); }
            Ok(json!({"ok":true,"sessionId":session,"bubbleId":request,"kind":kind,"action":action,"answers":answers}))
        }
    }

    #[test]
    fn native_decisions_keep_the_phone_payload_scoped_and_validate_the_route() {
        let mut frame=json!({"sessions":[{"id":"mcp-123-1"}],"viewSessionId":"mcp-123-1","waitSnapshot":{"sessionRuntimeStatuses":{}}});
        attach_composer_live(&mut frame,&json!({
            "mcp-123-1":{"source":"chatgpt","pendingDecision":{"source":"chatgpt","bubbleId":"r","kind":"ask_question","questions":[]}},
            "chatgpt-hidden":{"source":"chatgpt","pendingDecision":{"bubbleId":"secret"}}
        }));
        assert_eq!(frame["composerLive"]["mcp-123-1"]["pendingDecision"]["bubbleId"],"r");
        assert!(frame["composerLive"].get("chatgpt-hidden").is_none());
        attach_composer_live(&mut frame,&json!({}));
        assert!(frame["composerLive"].as_object().unwrap().is_empty(),"Empty live state explicitly clears an expired card");
        let host=Arc::new(ModeHost{inner:DirectHost{store:temp_store("decision-route"),wait:WaitState::default(),mirror:None},modes:Mutex::new(Vec::new()),live:json!({})});
        let port=spawn_server(&enabled_state("secret"),host);
        let payload=json!({"sessionId":"chatgpt-a","bubbleId":"r","kind":"ask_question","action":"accept","answers":[{"questionId":"q","text":"yes"}]});
        assert_eq!(http(port,"POST","/api/decision",Some(payload.clone())).0,401);
        assert_eq!(http(port,"POST","/api/decision?k=secret",Some(json!({"sessionId":"chatgpt-a"}))).0,400);
        let (status,body)=http(port,"POST","/api/decision?k=secret",Some(payload.clone()));
        assert_eq!(status,200);assert_eq!(body["answers"],payload["answers"]);
        let mut stale=payload;stale["bubbleId"]=json!("stale");
        assert_eq!(http(port,"POST","/api/decision?k=secret",Some(stale)).0,409);
    }

    #[test]
    fn mode_route_normalizes_and_rejects_missing_fields() {
        let host = Arc::new(ModeHost {
            inner: DirectHost {
                store: temp_store("mode-route"),
                wait: WaitState::default(),
                mirror: None,
            },
            modes: Mutex::new(Vec::new()),
            live: json!({}),
        });
        let port = spawn_server(
            &enabled_state("secret"),
            Arc::clone(&host) as Arc<dyn MobileHost>,
        );

        let (status, body) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({ "sessionId": "s1", "mode": "plan" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["unifiedMode"], "plan");
        assert_eq!(
            host.modes.lock().unwrap().as_slice(),
            [("s1".into(), "plan".into())]
        );

        let (status, body) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({ "sessionId": "s1", "mode": "ask" })),
        );
        assert_eq!(status, 200);
        assert_eq!(body["unifiedMode"], "agent");
        assert_eq!(host.modes.lock().unwrap()[1], ("s1".into(), "agent".into()));

        let (status, _) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({ "sessionId": "mcp-9-9", "mode": "bypassPermissions" })),
        );
        assert_eq!(status, 200);
        assert_eq!(
            host.modes.lock().unwrap()[2],
            ("mcp-9-9".into(), "bypassPermissions".into())
        );
        let (status, _) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({ "sessionId": "mcp-9-9", "mode": "ask" })),
        );
        assert_eq!(status, 200);
        assert_eq!(host.modes.lock().unwrap()[3].1, "ask");

        let (status, _) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({
                "sessionId": "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                "mode": "default"
            })),
        );
        assert_eq!(status, 200);
        assert_eq!(
            host.modes.lock().unwrap()[4],
            (
                "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                "default".into()
            )
        );
        let (status, _) = http(
            port,
            "POST",
            "/api/mode?k=secret",
            Some(json!({
                "sessionId": "chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                "mode": "default"
            })),
        );
        assert_eq!(status, 200);
        assert_eq!(host.modes.lock().unwrap()[5].1, "default");

        assert_eq!(
            http(
                port,
                "POST",
                "/api/mode?k=secret",
                Some(json!({ "mode": "plan" }))
            )
            .0,
            400
        );
        assert_eq!(
            http(
                port,
                "POST",
                "/api/mode?k=secret",
                Some(json!({ "sessionId": "s1" }))
            )
            .0,
            400
        );

        let plain = spawn_server(
            &enabled_state("secret"),
            Arc::new(DirectHost {
                store: temp_store("mode-default"),
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(
            plain,
            "POST",
            "/api/mode?k=secret",
            Some(json!({ "sessionId": "s1", "mode": "plan" })),
        );
        assert_eq!(status, 502);
        assert!(
            body["error"].as_str().unwrap().contains("不支持切换模式"),
            "{}",
            body
        );
    }

    #[test]
    fn composer_live_on_the_frame_is_slimmed_to_the_viewed_composer() {
        let cid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let store = temp_store("live-slim");
        store
            .op_append_message(cid, "assistant".into(), "hi".into(), true)
            .unwrap();
        let host = Arc::new(ModeHost {
            inner: DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            },
            modes: Mutex::new(Vec::new()),
            live: json!({
                cid: {
                    "unifiedMode": "plan",
                    "generating": true,
                    "pendingDecision": { "bubbleId": "b1", "title": "x" },
                    "modelConfig": { "modelName": "gpt-5" }
                },
                "other-id": { "unifiedMode": "chat", "generating": false }
            }),
        });
        let port = spawn_server(&enabled_state("secret"), host);
        let (_, body) = http(
            port,
            "GET",
            &format!("/api/state?k=secret&view={cid}"),
            None,
        );
        assert_eq!(body["composerLive"][cid]["unifiedMode"], "plan");
        assert_eq!(body["composerLive"][cid]["generating"], true);
        assert_eq!(body["composerLive"][cid]["pendingDecision"]["bubbleId"], "b1");
        assert!(body["composerLive"][cid].get("modelConfig").is_none());
        assert!(body["composerLive"].get("other-id").is_none());
    }

    #[test]
    fn the_outbox_survives_a_restart_and_is_wiped_when_sync_is_switched_off() {
        let dir = std::env::temp_dir().join(format!(
            "linger-mobile-outbox-persist-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(OUTBOX_FILE);

        // 第一「次进程」：排两条到 s1、一条到 s2。
        let first = enabled_state("secret");
        first.set_persist_dir(&dir);
        first.enqueue_outbox("s1", "一").unwrap();
        first.enqueue_outbox("s1", "二").unwrap();
        first.enqueue_outbox("s2", "别的会话").unwrap();
        assert!(file.is_file(), "每次入队都落盘");
        assert!(
            !dir.join("mobile-outbox.json.tmp").exists(),
            "临时文件改名后不留下"
        );

        // 第二「次进程」：从同一目录恢复，顺序与内容原样。
        let second = enabled_state("secret");
        assert_eq!(second.outbox_len("s1"), 0, "还没接上目录时是空的");
        second.set_persist_dir(&dir);
        assert_eq!(second.outbox_len("s1"), 2);
        assert_eq!(second.outbox_len("s2"), 1);
        let mut frame = json!({});
        second.attach_outbox(&mut frame, Some("s1"));
        assert_eq!(frame["outbox"][0]["text"], "一");
        assert_eq!(frame["outbox"][1]["text"], "二");
        // 再接一次同目录 = 幂等，不会把队列翻倍。
        second.set_persist_dir(&dir);
        assert_eq!(second.outbox_len("s1"), 2);

        // 撤回一条 → 文件跟着变；关开关 → 内存与文件都清空。
        let id = frame["outbox"][0]["id"].as_str().unwrap().to_string();
        assert!(second.remove_outbox("s1", &id));
        assert_eq!(load_outbox(&file)["s1"].len(), 1);
        second.configure(false, "secret".into());
        assert!(load_outbox(&file).is_empty(), "关同步后落盘的队列也清掉");

        // 坏文件不拖死服务：当空处理。
        std::fs::write(&file, "{not json").unwrap();
        let third = enabled_state("secret");
        third.set_persist_dir(&dir);
        assert_eq!(third.outbox_len("s1"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Web Push：账本挂进 MobileState ----

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-mobile-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 按端点尾巴回状态码；默认 201。
    struct ScriptedPush(Vec<(&'static str, u16)>);

    impl push::PushTransport for ScriptedPush {
        fn send(&self, request: &push::PushRequest) -> Result<u16, String> {
            Ok(self
                .0
                .iter()
                .find(|(tail, _)| request.endpoint.ends_with(tail))
                .map(|(_, status)| *status)
                .unwrap_or(201))
        }
    }

    #[test]
    fn a_vapid_key_is_minted_on_first_attach_and_subscriptions_survive_a_restart() {
        let dir = temp_dir("push-attach");
        let first = enabled_state("secret");
        assert!(first.push_public_key().is_none(), "没接目录就没钥");
        assert!(
            first
                .push_subscribe("phone-a", &push::fixtures::subscription_body("a"))
                .is_err(),
            "没钥不收订阅"
        );

        first.set_persist_dir(&dir);
        let key = first.push_public_key().expect("接上目录就有钥");
        assert!(dir.join(push::PUSH_FILE).is_file(), "新钥立刻落盘");
        assert_eq!(
            first
                .push_subscribe("phone-a", &push::fixtures::subscription_body("a"))
                .unwrap(),
            1
        );
        assert!(first.push_subscribed("phone-a"));
        assert!(!first.push_subscribed("phone-b"));

        // 「重启」：钥不变（换钥 = 所有手机重订），订阅还在。
        let second = enabled_state("secret");
        second.set_persist_dir(&dir);
        assert_eq!(second.push_public_key().unwrap(), key);
        assert!(second.push_subscribed("phone-a"));
        // 幂等：再接同目录不会重生钥。
        second.set_persist_dir(&dir);
        assert_eq!(second.push_public_key().unwrap(), key);

        assert!(second.push_unsubscribe("https://web.push.apple.com/QAbc/a"));
        assert!(!second.push_subscribed("phone-a"));
        assert!(!second.push_unsubscribe("https://web.push.apple.com/QAbc/a"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_pushes_reach_a_phone_whose_page_is_still_connected() {
        let dir = temp_dir("push-targets");
        let state = enabled_state("secret");
        state.set_persist_dir(&dir);
        for tail in ["visible", "hidden", "offline", "muted"] {
            state
                .push_subscribe(
                    &format!("phone-{tail}"),
                    &push::fixtures::subscription_body(tail),
                )
                .unwrap();
        }
        // visible 与 hidden 都连着 SSE；offline 与 muted 没连——muted 那台还开了免打扰。
        let (_g1, _rx1, _) = state.register_client("phone-visible", Some("s1".into()));
        let (_g2, _rx2, _) = state.register_client("phone-hidden", None);
        assert!(state.set_client_hidden("phone-hidden", true));
        assert!(
            !state.set_client_hidden("phone-offline", true),
            "没连着的报不了"
        );
        assert_eq!(state.push_set_muted("phone-muted", true), 1);

        let targets_sorted = |state: &MobileState| {
            let inner = state.inner.lock().unwrap();
            let mut clients: Vec<String> = MobileState::push_targets_for_turn(&inner)
                .iter()
                .map(|s| s.client.clone())
                .collect();
            clients.sort_unstable();
            clients
        };
        assert_eq!(
            targets_sorted(&state),
            vec!["phone-hidden", "phone-offline", "phone-visible"],
            "页面还连着、报自己可见，也要推；开了免打扰的即便没连着也不推"
        );

        // 回到前台仍是目标。锁屏时 iOS 也会把页面报成可见。
        assert!(state.set_client_hidden("phone-hidden", false));
        assert_eq!(
            targets_sorted(&state),
            vec!["phone-hidden", "phone-offline", "phone-visible"]
        );

        // 关了免打扰 → 回到目标里。
        assert_eq!(state.push_set_muted("phone-muted", false), 1);
        assert_eq!(
            targets_sorted(&state),
            vec![
                "phone-hidden",
                "phone-muted",
                "phone-offline",
                "phone-visible"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delivering_prunes_dead_subscriptions_from_memory_and_disk() {
        let dir = temp_dir("push-prune");
        let state = enabled_state("secret");
        state.set_persist_dir(&dir);
        for tail in ["ok", "gone", "flaky"] {
            state
                .push_subscribe(
                    &format!("phone-{tail}"),
                    &push::fixtures::subscription_body(tail),
                )
                .unwrap();
        }
        let targets: Vec<push::Subscription> = {
            let inner = state.inner.lock().unwrap();
            inner.push.subscriptions().to_vec()
        };
        let transport = ScriptedPush(vec![("gone", 410), ("flaky", 503)]);
        let report = state.push_deliver_now(b"{}", Some("t"), &targets, &transport, "test");
        assert_eq!(report.sent, 1);
        assert_eq!(report.failed, 1, "503 保留订阅");
        assert_eq!(report.pruned.len(), 1);
        assert!(!state.push_subscribed("phone-gone"), "410 的从内存删掉");
        assert!(state.push_subscribed("phone-flaky"));
        let reloaded = push::PushBook::load(&dir.join(push::PUSH_FILE));
        assert!(reloaded.for_client("phone-gone").is_empty(), "也从盘上删掉");
        assert_eq!(reloaded.subscriptions().len(), 2);

        assert!(
            state
                .push_test("phone-nobody", Duration::from_millis(1))
                .is_err(),
            "没订阅的手机测不了"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_routes_serve_the_worker_freely_and_gate_the_api_behind_the_token() {
        let dir = temp_dir("push-routes");
        let store = temp_store("push-routes-store");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );

        // SW 与页面侧脚本是静态资源：免 token，且必须是 JS 类型（否则浏览器拒绝注册 SW）。
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(b"GET /sw.js HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.contains("Content-Type: text/javascript"), "{text}");
        assert!(
            text.contains("addEventListener('push'"),
            "SW 要处理 push 事件"
        );
        assert!(
            !text.contains("addEventListener('fetch'"),
            "SW 绝不能带 fetch 处理器"
        );
        let (status, push_js) = http_raw(port, "GET", "/push.js", None);
        assert_eq!(status, 200);
        assert!(push_js.contains("window.lingerPush"));

        // 钥没就绪（没接数据目录）→ 503；接上 → 公钥；不带 token 一律 401。
        assert_eq!(http(port, "GET", "/api/push/key", None).0, 401);
        assert_eq!(http(port, "GET", "/api/push/key?k=secret", None).0, 503);
        state.set_persist_dir(&dir);
        let (status, key) = http(port, "GET", "/api/push/key?k=secret", None);
        assert_eq!(status, 200);
        assert_eq!(
            key["publicKey"].as_str().unwrap().len(),
            87,
            "65 字节公钥的 base64url"
        );

        // 订阅：形状不对 400；对了记一条；同 endpoint 再来还是一条。
        let body = push::fixtures::subscription_body("r1");
        assert_eq!(
            http(port, "POST", "/api/push/subscribe", Some(body.clone())).0,
            401
        );
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/subscribe?k=secret&client=phone-r",
                Some(json!({ "endpoint": "x" }))
            )
            .0,
            400
        );
        let (status, first) = http(
            port,
            "POST",
            "/api/push/subscribe?k=secret&client=phone-r",
            Some(body.clone()),
        );
        assert_eq!(status, 200);
        assert_eq!(first["count"], 1);
        let (_, again) = http(
            port,
            "POST",
            "/api/push/subscribe?k=secret&client=phone-r",
            Some(body),
        );
        assert_eq!(again["count"], 1);
        assert!(state.push_subscribed("phone-r"));

        // 测试推送：没订阅的手机 404；有订阅的排上（真正出网在后台线程，这里不等它）。
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/test?k=secret&client=phone-none",
                Some(json!({}))
            )
            .0,
            404
        );
        let (status, scheduled) = http(
            port,
            "POST",
            "/api/push/test?k=secret&client=phone-r",
            Some(json!({})),
        );
        assert_eq!(status, 200);
        assert_eq!(scheduled["delayMs"], PUSH_TEST_DELAY.as_millis() as u64);

        // 免打扰：同样过 token 门；body 缺 muted 400；置位后落盘（回读账本）；没订阅的手机改动 0。
        let muted_of = |client: &str| {
            push::PushBook::load(&dir.join(push::PUSH_FILE)).for_client(client)[0].muted
        };
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/mute?client=phone-r",
                Some(json!({ "muted": true }))
            )
            .0,
            401
        );
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/mute?k=secret&client=phone-r",
                Some(json!({}))
            )
            .0,
            400
        );
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/mute?k=secret&client=phone-r",
                Some(json!({ "muted": "yes" }))
            )
            .0,
            400,
            "muted 必须是 bool"
        );
        assert!(!muted_of("phone-r"), "订阅体没带 muted → 账本里是 false");
        let (status, muted) = http(
            port,
            "POST",
            "/api/push/mute?k=secret&client=phone-r",
            Some(json!({ "muted": true })),
        );
        assert_eq!(status, 200);
        assert_eq!(muted["muted"], true);
        assert_eq!(muted["changed"], 1);
        assert!(muted_of("phone-r"), "免打扰位已落盘");
        let (_, nobody) = http(
            port,
            "POST",
            "/api/push/mute?k=secret&client=phone-none",
            Some(json!({ "muted": true })),
        );
        assert_eq!(nobody["changed"], 0, "没订阅的手机没得改，但也不是错");
        // 手机重新上报订阅时带着 muted：以手机为准。
        let mut quiet_body = push::fixtures::subscription_body("r1");
        quiet_body["muted"] = json!(false);
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/subscribe?k=secret&client=phone-r",
                Some(quiet_body)
            )
            .0,
            200
        );
        assert!(
            !muted_of("phone-r"),
            "订阅体带 muted:false 盖掉了账本里的 true"
        );

        // 退订：缺 endpoint 400；对上就删。
        assert_eq!(
            http(
                port,
                "POST",
                "/api/push/unsubscribe?k=secret",
                Some(json!({}))
            )
            .0,
            400
        );
        let (status, removed) = http(
            port,
            "POST",
            "/api/push/unsubscribe?k=secret",
            Some(json!({ "endpoint": "https://web.push.apple.com/QAbc/r1" })),
        );
        assert_eq!(status, 200);
        assert_eq!(removed["removed"], true);
        assert!(!state.push_subscribed("phone-r"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_view_route_records_page_visibility() {
        let store = temp_store("view-hidden");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (_g, _rx, _) = state.register_client("phone-v", None);
        let hidden = |state: &MobileState| state.inner.lock().unwrap().clients["phone-v"].hidden;
        assert!(!hidden(&state), "新连接默认可见");
        assert_eq!(
            http(
                port,
                "POST",
                "/api/view?k=secret&client=phone-v",
                Some(json!({ "sessionId": null, "hidden": true }))
            )
            .0,
            200
        );
        assert!(hidden(&state));
        assert_eq!(
            http(
                port,
                "POST",
                "/api/view?k=secret&client=phone-v",
                Some(json!({ "sessionId": "s1" }))
            )
            .0,
            200
        );
        assert!(hidden(&state), "没带 hidden 就不改");
        assert_eq!(
            http(
                port,
                "POST",
                "/api/view?k=secret&client=phone-v",
                Some(json!({ "sessionId": "s1", "hidden": false }))
            )
            .0,
            200
        );
        assert!(!hidden(&state));
    }

    #[test]
    fn reconnect_keeps_a_locked_phone_hidden() {
        let state = enabled_state("secret");
        let (_g, _rx, _) = state.register_client("phone-lock", None);
        assert!(
            !state.inner.lock().unwrap().clients["phone-lock"].hidden,
            "第一次连上默认正在看"
        );
        assert!(state.set_client_hidden("phone-lock", true));
        let (_g2, _rx2, _) = state.register_client("phone-lock", Some("s1".into()));
        assert!(
            state.inner.lock().unwrap().clients["phone-lock"].hidden,
            "锁屏后 SSE 重连不得把这台手机当成正在看着"
        );
        let (_g3, _rx3, _) = state.register_client("phone-fresh", None);
        assert!(
            !state.inner.lock().unwrap().clients["phone-fresh"].hidden,
            "另一台第一次打开仍是可见"
        );
    }

    #[test]
    fn the_turn_payload_prefixes_the_title_and_falls_back_on_an_empty_body() {
        let notice = json!({ "sessionId": "s1", "title": "修登录页", "body": "改好了，看看？" });
        let payload: Value = serde_json::from_slice(&push_payload_for_turn(&notice)).unwrap();
        assert_eq!(payload["title"], "Linger · 修登录页");
        assert_eq!(payload["body"], "改好了，看看？");
        assert_eq!(payload["tag"], "linger-turn-s1");
        assert_eq!(payload["sessionId"], "s1");

        let bare = json!({ "sessionId": "s2", "title": "  ", "body": "" });
        let payload: Value = serde_json::from_slice(&push_payload_for_turn(&bare)).unwrap();
        assert_eq!(payload["title"], "Linger");
        assert_eq!(payload["body"], "回来了，等你回复");
    }

    /// `composer.getStatus` 把 composer 头原样带出；配置藏在 `modelConfig` 里，形状与补丁写入时一致。
    #[test]
    fn the_last_sessions_model_config_is_read_from_the_composer_header() {
        let status = json!({
            "composerId": "cmp-1",
            "status": "completed",
            "modelConfig": {
                "modelName": "gpt-5",
                "maxMode": true,
                "selectedModels": [{
                    "modelId": "gpt-5",
                    "parameters": [
                        { "id": "effort", "value": "high" },
                        { "id": "fast", "value": "true" },
                        { "id": "broken", "value": 1 }
                    ]
                }]
            }
        });
        let config = model_config_of(&status).expect("有 modelName 就能抠出来");
        assert_eq!(config["modelName"], "gpt-5");
        assert_eq!(config["maxMode"], true);
        assert_eq!(
            config["params"].as_array().unwrap().len(),
            2,
            "非字符串值的参数丢掉"
        );
        assert_eq!(config["params"][1]["id"], "fast");

        // 没参数也算有配置；没 modelName / 没 modelConfig 就是 None。
        let bare = json!({ "modelConfig": { "modelName": "claude-4-sonnet" } });
        let config = model_config_of(&bare).unwrap();
        assert_eq!(config["maxMode"], false);
        assert_eq!(config["params"].as_array().unwrap().len(), 0);
        assert!(model_config_of(&json!({ "modelConfig": { "modelName": "  " } })).is_none());
        assert!(model_config_of(&json!({ "status": "idle" })).is_none());
        assert!(model_config_of(&Value::Null).is_none());
    }

    /// 7802 绑在 0.0.0.0：同一 Wi-Fi 上的任何设备都能连。巨大的 Content-Length 不能让桌面照单分配，
    /// 连上不说话的也不能永久占一个线程——两条都在验 token 之前就要挡住。
    #[test]
    fn oversized_bodies_get_413_and_silent_connections_time_out() {
        let store = temp_store("hardening");
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store,
            wait: WaitState::default(),
            mirror: None,
        });
        let port = spawn_server(&state, Arc::clone(&host));

        assert_eq!(body_limit("POST", "/api/compose"), MAX_REPLY_BODY_BYTES);
        assert_eq!(body_limit("POST", "/api/session-autonomy"), MAX_REPLY_BODY_BYTES);
        assert_eq!(body_limit("POST", "/api/grok/create"), MAX_BODY_BYTES);
        // 非发图接口：声称 8 MiB、实际只发几个字节，不等正文读完就按 413 打回。
        // `/api/compose` 现在跟回复一样能带图，不能再拿它当 1MB 闸门。
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .write_all(
                b"POST /api/grok/create?k=secret HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: 8388608\r\nConnection: close\r\n\r\n{\"a\":1}",
            )
            .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("413 response");
        let text = String::from_utf8_lossy(&raw);
        assert!(text.starts_with("HTTP/1.1 413 "), "{text}");
        assert!(text.contains("too large"));

        // 发图接口超过 8×12MB+1MB 同样在读正文前 413。
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let over = MAX_REPLY_BODY_BYTES + 1;
        let head = format!(
            "POST /api/reply?k=secret HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {over}\r\nConnection: close\r\n\r\n{{\"a\":1}}"
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("reply 413 response");
        let text = String::from_utf8_lossy(&raw);
        assert!(text.starts_with("HTTP/1.1 413 "), "{text}");

        // 超过旧的 1MB、仍低于发图上限：正文要读完并进入路由，不能再 413。
        let payload = json!({ "sessionId": "s1", "text": "a".repeat(1_200_000) }).to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let head = format!(
            "POST /api/reply?k=secret HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(payload.as_bytes()).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("accepted reply");
        let text = String::from_utf8_lossy(&raw);
        assert!(
            text.starts_with("HTTP/1.1 200 "),
            "1.2MB 的回复不该被 1MB 总闸拒绝: {text}"
        );

        // 半开连接：直接对着一条 accept 出来的流跑处理函数（用短超时），应在超时后放弃而不是永远读。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _idle_client = TcpStream::connect(addr).unwrap();
        let (server_side, _) = listener.accept().unwrap();
        let started = std::time::Instant::now();
        let result =
            handle_client_with_timeout(server_side, &state, &host, Duration::from_millis(300));
        assert!(result.is_err(), "不发数据的连接应以读错误收尾");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "应在读超时后很快放弃，实际等了 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_queued_message_stays_queued_when_the_desktop_answers_the_wait_first() {
        let store = temp_store("outbox-race");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "先干活".into(), true)
            .unwrap();
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: wait.clone(),
            mirror: None,
        });
        state.enqueue_outbox("s1", "手机排的").unwrap();

        // 桌面抢先回了这条等待。
        wait.enqueue(wait_request("r1", "s1"), None, None);
        crate::commands::resolve_and_append(&store, &wait, "s1", "桌面答的".into(), Vec::new())
            .unwrap();
        // 冲刷落空：消息放回队首，等下一条等待；不会双发。
        assert!(!state.flush_outbox("s1", host.as_ref()));
        assert_eq!(state.outbox_len("s1"), 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s1")
                .map(|s| s.messages.iter().map(|m| m.body.clone()).collect())
                .unwrap_or_default()
        });
        assert_eq!(bodies, vec!["先干活", "桌面答的"], "手机排的那条不能被落盘");
    }

    #[test]
    fn replying_to_the_wrong_session_never_steals_another_sessions_wait() {
        let store = temp_store("reply-wrong");
        let wait = WaitState::default();
        wait.enqueue(wait_request("r1", "s1"), None, None);

        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let (_, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s2", "text": "投错了" })),
        );
        // s2 没有等待 → 进 s2 自己的队列；s1 的等待一根毫毛都不能动。
        assert_eq!(body["queued"], true);
        assert!(
            wait.has_pending_for_session("s1"),
            "s1 的等待不能被 s2 的回复摘走"
        );
        assert_eq!(state.outbox_len("s1"), 0);
        assert_eq!(state.outbox_len("s2"), 1);
    }

    #[test]
    fn a_reply_without_session_or_text_is_a_bad_request() {
        let store = temp_store("reply-bad");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );

        let (status, _) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "text": "缺会话" })),
        );
        assert_eq!(status, 400);
        let (status, _) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "   " })),
        );
        assert_eq!(status, 400);
    }

    #[test]
    fn a_phone_image_is_queued_without_its_bytes_and_lands_in_the_bubble() {
        let dir = std::env::temp_dir().join(format!(
            "linger-mobile-phone-image-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = temp_store("phone-image");
        store
            .op_append_message("s1", "assistant".into(), "先干活".into(), true)
            .unwrap();
        let wait = WaitState::default();
        let state = enabled_state("secret");
        state.set_persist_dir(&dir);
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: wait.clone(),
            mirror: None,
        });
        let port = spawn_server(&state, Arc::clone(&host));
        let image = json!({ "name": "shot.png", "mimeType": "image/png", "data": "aaaa" });

        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "", "images": [image.clone()] })),
        );
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["queued"], true);

        let (_, frame) = http(port, "GET", "/api/state?k=secret&view=s1", None);
        assert_eq!(frame["outbox"][0]["text"], "");
        assert_eq!(frame["outbox"][0]["imageCount"], 1);
        assert!(
            frame["outbox"][0].get("images").is_none(),
            "帧里不能带 base64"
        );
        assert!(frame["outbox"][0].get("data").is_none());

        let loaded = load_outbox(&dir.join(OUTBOX_FILE));
        assert_eq!(loaded["s1"][0].images[0]["data"], "aaaa");

        let (tx, rx) = mpsc::channel();
        wait.enqueue(wait_request("r-img", "s1"), Some("client".into()), Some(tx));
        assert!(state.flush_outbox("s1", host.as_ref()));
        let _frame = rx.recv().expect("bridge resolve frame").to_frame();
        let last = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "s1")
                .and_then(|s| s.messages.last().cloned())
                .unwrap()
        });
        assert!(
            last.body.contains("data:image/png;base64,aaaa"),
            "气泡里要看见图: {}",
            last.body
        );
        assert_eq!(state.outbox_len("s1"), 0);

        let nine: Vec<_> = (0..9).map(|_| image.clone()).collect();
        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "x", "images": nine })),
        );
        assert_eq!(status, 400);
        assert!(body["error"].as_str().unwrap_or("").contains('8'));
        let (status, _) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({
                "sessionId": "s1",
                "text": "",
                "images": [{ "name": "n.txt", "mimeType": "text/plain", "data": "aaaa" }]
            })),
        );
        assert_eq!(status, 400);

        wait.enqueue(wait_request("r-img2", "s1"), None, None);
        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "s1", "text": "看图", "images": [image] })),
        );
        assert_eq!(status, 200, "{body}");
        assert!(body.get("queued").is_none(), "有等待时图片直接发出");
        assert!(!wait.has_pending_for_session("s1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phone_reply_images_normalize_jpeg_and_reject_an_oversized_blob() {
        let ok = phone_reply_images(&json!({
            "images": [{ "name": "a.jpg", "mimeType": "image/jpg", "data": "aaaa" }]
        }))
        .unwrap();
        assert_eq!(ok[0]["mimeType"], "image/jpeg");
        assert!(phone_reply_images(&json!({})).unwrap().is_empty());
        let big = "a".repeat(12 * 1024 * 1024 + 1);
        assert!(phone_reply_images(&json!({
            "images": [{ "name": "big.png", "mimeType": "image/png", "data": big }]
        }))
        .is_err());
    }

    #[test]
    fn an_image_only_outbox_item_can_keep_an_empty_caption() {
        let state = enabled_state("secret");
        let (id, _) = state
            .enqueue_outbox_with(
                "s1",
                "",
                &[json!({ "name": "a.png", "mimeType": "image/png", "data": "aaaa" })],
            )
            .unwrap();
        assert!(state.update_outbox("s1", &id, "  ").unwrap());
        assert!(state.update_outbox("s1", "missing", "  ").is_err());
    }

    // ---- 静态资源（步 5）----

    #[test]
    fn unbound_grok_bot_reply_is_refused_not_queued() {
        let store = temp_store("reply-unbound");
        store.op_upsert_empty_session("grokbot-unbound").unwrap();
        store
            .mutate_sessions(|s| {
                if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == "grokbot-unbound") {
                    sess.extra.insert("platform".into(), json!("grok-bot"));
                    // deliberately no botAgentId
                }
            })
            .unwrap();
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );
        let (status, body) = http(
            port,
            "POST",
            "/api/reply?k=secret",
            Some(json!({ "sessionId": "grokbot-unbound", "text": "should refuse" })),
        );
        assert_eq!(status, 400, "unbound bot must refuse: {body}");
        assert_eq!(body["ok"], false);
        assert!(
            body["error"].as_str().unwrap_or("").contains("unbound"),
            "clear unbound error expected, got {body}"
        );
        assert_eq!(state.outbox_len("grokbot-unbound"), 0);
    }
    #[test]
    fn static_assets_are_served_without_a_token_but_not_when_disabled() {
        let store = temp_store("static");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );

        let (status, body) = http_raw(port, "GET", "/", None);
        assert_eq!(status, 200);
        assert!(body.contains("<title>Linger</title>"), "首页要给出手机壳");
        let (app_status, app_js) = http_raw(port, "GET", "/app.js", None);
        assert_eq!(app_status, 200);
        assert!(app_js.contains("lingerMobileInitCreateModes"));
        assert_eq!(http_raw(port, "GET", "/app.css", None).0, 200);
        assert_eq!(http_raw(port, "GET", "/manifest.webmanifest", None).0, 200);
        assert_eq!(http_raw(port, "GET", "/icon.png", None).0, 200);
        // 气泡渲染器：index.html 在 app.js 之前引它，缺了整页聊天退回纯文本兜底。
        let (status, markdown_it) = http_raw(port, "GET", "/markdown-it.umd.min.js", None);
        assert_eq!(status, 200);
        assert!(
            markdown_it.contains("markdownit="),
            "UMD 要把 markdownit 挂到全局"
        );
        let markdown_it_at = body
            .find("/markdown-it.umd.min.js")
            .expect("index.html 引 markdown-it");
        let app_js_at = body.find("/app.js").expect("index.html 引 app.js");
        assert!(
            markdown_it_at < app_js_at,
            "index.html 必须先加载 markdown-it 再加载 app.js"
        );
        // 页面本身不含会话数据；API 照旧要 token。
        assert_eq!(http(port, "GET", "/api/state", None).0, 401);

        state.configure(false, "secret".into());
        assert_eq!(
            http_raw(port, "GET", "/", None).0,
            403,
            "软停时连页面都不给"
        );
    }

    // ---- manifest：只对带对 token 的请求把 start_url 嵌 token（iOS 主屏幕应用独立存储）----

    #[test]
    fn the_manifest_embeds_the_token_in_start_url_only_for_an_authenticated_fetch() {
        let store = temp_store("manifest");
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store,
                wait: WaitState::default(),
                mirror: None,
            }),
        );

        let (status, plain) = http_raw(port, "GET", "/manifest.webmanifest", None);
        assert_eq!(status, 200);
        // 通用版没有 start_url：iOS 抓 manifest 太早、拿到的就是这份，写了固定 start_url 会盖掉
        // 当前页面地址（地址栏里带着 token 的那个）。
        assert!(
            !plain.contains("start_url"),
            "路人拿到的通用版不写 start_url"
        );
        assert!(!plain.contains("secret"));
        assert!(!plain.contains("{{"), "占位符必须替换掉");
        let parsed: Value = serde_json::from_str(&plain).expect("generic manifest is valid JSON");
        assert_eq!(parsed["display"], "standalone");

        let (_, wrong) = http_raw(port, "GET", "/manifest.webmanifest?k=nope", None);
        assert!(
            !wrong.contains("start_url"),
            "token 错也只给通用版，不是 401——manifest 是静态资源"
        );
        assert!(!wrong.contains("secret"));

        let (status, mine) = http_raw(port, "GET", "/manifest.webmanifest?k=secret", None);
        assert_eq!(status, 200);
        assert!(
            mine.contains("\"start_url\": \"/?k=secret\""),
            "带对 token 的 start_url 用 query 带凭据"
        );
        let parsed: Value = serde_json::from_str(&mine).expect("manifest is valid JSON");
        assert_eq!(parsed["display"], "standalone");
    }

    // ---- 配对页：有中继给两个码，没中继只给局域网码（5d）----

    #[test]
    fn the_pair_page_carries_the_remote_url_only_when_a_relay_is_configured() {
        let store = temp_store("pair-page");
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store,
            wait: WaitState::default(),
            mirror: None,
        });
        let port = spawn_server(&state, Arc::clone(&host));

        let (status, page) = http_raw(port, "GET", "/pair?k=secret", None);
        assert_eq!(status, 200);
        assert!(
            page.contains("var REMOTE_URL = \"\";"),
            "没配中继：远程地址为空串"
        );
        assert!(
            page.contains("/?k=secret#k=secret\";"),
            "局域网地址同时带 query 和 fragment，扫码丢掉 # 也能配对"
        );
        assert!(!page.contains("{{"), "模板占位符必须全部替换掉");

        // 配上中继（指向本机一个拒绝连接的端口，pull 线程会自己退避，不影响页面渲染）。
        state.ensure_relay(
            Arc::clone(&host),
            Some(RelayConfig {
                url: "http://127.0.0.1:9".into(),
                secret: "relay-secret".into(),
            }),
        );
        let (_, page) = http_raw(port, "GET", "/pair?k=secret", None);
        assert!(
            page.contains("var REMOTE_URL = \"http://127.0.0.1:9\";"),
            "配了中继：远程地址是中继根地址，不再夹带桌面 token"
        );
        assert!(
            page.contains("document.getElementById('lan').hidden = true"),
            "配了中继时脚本藏起局域网码"
        );
        assert!(
            page.contains("var APP_URL = \"\";"),
            "配了中继后配对页不再写入局域网地址"
        );
        assert!(
            !page.contains("/?k=secret"),
            "局域网 token 不能留在配了中继的配对页里"
        );
        assert!(
            !page.contains("relay-secret"),
            "中继密钥绝不能出现在配对页里"
        );
        state.ensure_relay(Arc::clone(&host), None);
    }

    #[test]
    fn the_desktop_pair_url_exists_only_while_the_service_runs_with_a_token() {
        // 还没跑：没端口就没地址。
        let state = enabled_state("secret");
        assert_eq!(pair_url(&state), None);

        let store = temp_store("pair-url");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store,
            wait: WaitState::default(),
            mirror: None,
        });
        let port = spawn_server(&state, host);
        assert_eq!(
            pair_url(&state).as_deref(),
            Some(format!("http://127.0.0.1:{port}/pair?k=secret").as_str()),
            "loopback + ?k=token，正是 /pair 在本地传输下放行的形状"
        );

        // 开关关掉：端口还占着，但地址不再给（配对页此时全是 403）。
        state.configure(false, "secret".into());
        assert_eq!(pair_url(&state), None);
        // 开着但 token 空：同样不给。
        state.configure(true, String::new());
        assert_eq!(pair_url(&state), None);
    }

    // ---- 分发器按传输区分（中继 5a）----

    fn request(method: &str, path: &str, query: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            body: String::new(),
        }
    }

    fn status_of(d: Dispatch) -> u16 {
        match d {
            Dispatch::Response(r) => r.status,
            Dispatch::Sse { .. } => panic!("expected a plain response, got an SSE hand-off"),
        }
    }

    #[test]
    fn phone_compose_workspace_availability_tracks_removed_and_restored_directories() {
        let store = temp_store("compose-workspace-availability");
        let current = store.dir().join("current/linger");
        let old = store.dir().join("old/linger");
        for (id, path) in [("chatgpt-current", &current), ("chatgpt-old", &old)] {
            std::fs::create_dir_all(path).unwrap();
            store.op_upsert_empty_session(id).unwrap();
            store.op_restamp_workspace(id, path.to_str().unwrap()).unwrap();
        }
        let state = enabled_state("fixture-key");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: WaitState::default(),
            mirror: None,
        });
        let path = "/api/compose/workspace-availability";
        assert_eq!(status_of(dispatch(&state, &host, &request("GET", path, ""), Transport::Local)), 401);
        let read = || {
            let Dispatch::Response(response) = dispatch(&state, &host, &request("GET", path, "k=fixture-key"), Transport::Local) else {
                panic!("expected a workspace availability response");
            };
            assert_eq!(response.status, 200);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        assert_eq!(read()["unavailableWorkspaces"], json!([]));
        std::fs::remove_dir(&old).unwrap();
        assert_eq!(read()["unavailableWorkspaces"], json!([old.to_str().unwrap()]));
        std::fs::create_dir(&old).unwrap();
        assert_eq!(read()["unavailableWorkspaces"], json!([]));
        std::fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn phone_activation_policy_checks_new_operations_on_every_transport() {
        struct PolicyHost(std::sync::atomic::AtomicBool);
        impl MobileHost for PolicyHost {
            fn activation_block(&self) -> Option<crate::license::AccessBlock> {
                self.0.load(Ordering::SeqCst).then_some(crate::license::AccessBlock::ActivationRequired)
            }
            fn state_json(&self, _: Option<&str>) -> Value { json!({ "ok": true }) }
            fn reply(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn mirror_unsubscribe(&self, _: &str, _: &str) { unreachable!() }
            fn mirror_snapshot(&self, _: &str) -> Value { unreachable!() }
        }

        let concrete = Arc::new(PolicyHost(std::sync::atomic::AtomicBool::new(true)));
        let host: Arc<dyn MobileHost> = concrete.clone();
        let state = enabled_state("secret");
        let generation = state.inner.lock().unwrap().relay.generation;
        let pair = request("POST", "/api/compose", "k=wrong");
        assert_eq!(status_of(dispatch(&state, &host, &pair, Transport::Local)), 401);
        for (transport, auth, generation) in [
            (Transport::Local, "k=secret", None),
            (Transport::Relay, "relayAuth=1", Some(generation)),
            (Transport::RelayEncrypted, "relayAuth=1", Some(generation)),
        ] {
            let send = |method, path| {
                dispatch_context(&state, &host, &request(method, path, auth), transport, generation)
            };
            for path in ["/api/compose", "/api/reply", "/api/antigravity/repair", "/api/chatgpt/repair", "/api/antigravity/quota-refresh"] {
                let Dispatch::Response(response) = send("POST", path) else { panic!("expected response"); };
                assert_eq!(response.status, 409);
                let body: Value = serde_json::from_slice(&response.body).unwrap();
                assert_eq!(body["code"], "activation_required");
                assert_eq!(body["deliveryRejected"], true);
            }
            assert_eq!(status_of(send("GET", "/api/connection")), 200);
            assert_eq!(status_of(send("GET", "/api/reply-status")), 404);
            concrete.0.store(false, Ordering::SeqCst);
            assert_eq!(status_of(send("POST", "/api/compose")), 400);
            concrete.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn mobile_chatgpt_compose_catalog_read_allows_concurrent_requests_and_rechecks_pairing() {
        use std::sync::mpsc;

        struct SlowCatalogHost {
            started: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl MobileHost for SlowCatalogHost {
            fn state_json(&self, _: Option<&str>) -> Value { json!({"ok":true}) }
            fn reply(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { unreachable!() }
            fn mirror_unsubscribe(&self, _: &str, _: &str) { unreachable!() }
            fn mirror_snapshot(&self, _: &str) -> Value { unreachable!() }
            fn chatgpt_models(&self) -> Result<Value, String> {
                self.started.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(json!({"ok":true,"models":[{"id":"old-account-model"}]}))
            }
        }

        let state = enabled_state("original-key");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let host: Arc<dyn MobileHost> = Arc::new(SlowCatalogHost { started: started_tx, release: Mutex::new(release_rx) });
        thread::scope(|scope| {
            let read = scope.spawn(|| dispatch(&state, &host,
                &request("GET", "/api/chatgpt/models", "k=original-key"), Transport::Local));
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let available = state.auth_gate.try_lock().is_some();
            if available {
                state.configure(true, "new-key".into());
            }
            release_tx.send(()).unwrap();
            let response = read.join().unwrap();
            assert!(available, "an in-flight model read must release the pairing lock");
            assert_eq!(status_of(response), 409);
        });
    }

    #[test]
    fn client_accounts_phone_route_requires_pairing_and_denies_registration() {
        let state = enabled_state("account-controls-key");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: temp_store("client-account-controls"),
            wait: WaitState::default(),
            mirror: None,
        });
        let mut action = request("POST", "/api/client-accounts", "");
        action.body = json!({"action":"list"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 401);
        action.query = "k=account-controls-key".into();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 200);
        action.body = json!({"action":"reorder","revision":0,"ids":[]}).to_string();
        // The paired caller reaches the registry's validation. An empty registry has no order.
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        action.body = json!({"action":"remove","revision":0,"id":"missing"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        // A paired assisted-alignment request reaches registry validation, not
        // the mobile registration gate. No target is available in this store.
        action.body = json!({"action":"alignDesktop","revision":0,"id":"missing"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        action.body = json!({"action":"refreshQuota","revision":0,"id":"missing"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        action.body = json!({"action":"refreshQuota","clientId":"antigravity","revision":0,"id":"missing"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        for client in ["grok", "cursor"] {
            action.body = json!({"action":"list","clientId":client}).to_string();
            let listed = dispatch(&state, &host, &action, Transport::Local);
            assert_eq!(status_of(listed), 200);
            // Test builds never invoke the real Grok CLI. The paired request
            // reaches the display-only probe and returns unavailable, not a
            // ticket; revision mismatch is rejected before probing.
            action.body = json!({"action":"readCurrentQuota","clientId":client,"revision":0}).to_string();
            let Dispatch::Response(response) = dispatch(&state, &host, &action, Transport::Local) else { panic!("quota response"); };
            assert_eq!(response.status, 200);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["clientId"], client);
            assert_eq!(body["status"], "unavailable");
            assert!(body.get("candidateId").is_none());
            assert!(body.get("label").is_none());
            action.body = json!({"action":"readCurrentQuota","clientId":client,"revision":1}).to_string();
            assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        }
        action.body = json!({"action":"readCurrentQuota","clientId":"grok","revision":0}).to_string();
        action.query.clear();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 401);
        action.query = "relayAuth=1".into();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 401, "local requests may not spoof relay auth");
        action.query = "k=unrelated-device".into();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 401);
        let generation = state.inner.lock().unwrap().relay.generation;
        action.query = "relayAuth=1".into();
        assert_eq!(status_of(dispatch_context(&state, &host, &action, Transport::RelayEncrypted, Some(generation.wrapping_add(1)))), 409);
        action.query = "k=account-controls-key".into();
        for body in [
            json!({"action":"register","path":"/some/profile"}),
            json!({"action":"detectCurrent","revision":0}),
            json!({"action":"readCurrentQuota","revision":0}),
            json!({"action":"readCurrentQuota","clientId":"chatgpt","revision":0}),
            json!({"action":"readCurrentQuota","clientId":"grok-bot","revision":0}),
            json!({"action":"readCurrentQuota","clientId":"grok","revision":0,"id":"other"}),
            json!({"action":"readCurrentQuota","clientId":"cursor","revision":0,"path":"/fixture"}),
            json!({"action":"readCurrentQuota","clientId":"cursor","revision":0,"token":"invalid"}),
            json!({"action":"registerCurrent","revision":0,"candidateId":"test"}),
            json!({"action":"select","id":"test","path":"/some/profile"}),
            json!({"action":"select","clientId":"claude","id":"test","path":"/some/profile"}),
            json!({"action":"alignDesktop","clientId":"claude","id":"test","revision":0}),
            json!({"action":"alignDesktop","clientId":"antigravity","id":"test","revision":0}),
            json!({"action":"alignDesktop","id":"test","revision":0,"path":"/some/profile"}),
            json!({"action":"alignDesktop","id":"test","revision":0,"command":"unsupported"}),
            json!({"action":"refreshQuota","clientId":"claude","id":"test","revision":0}),
            json!({"action":"refreshQuota","clientId":"grok","id":"test","revision":0}),
            json!({"action":"refreshQuota","clientId":"cursor","id":"test","revision":0}),
            json!({"action":"refreshQuota","clientId":"antigravity","id":"test","revision":0,"path":"/some/profile"}),
            json!({"action":"refreshQuota","clientId":"antigravity","id":"test","revision":0,"token":"invalid"}),
            json!({"action":"refreshQuota","id":"test","revision":0,"path":"/some/profile"}),
            json!({"action":"refreshQuota","id":"test","revision":0,"token":"invalid"}),
            json!({"action":"login"}),
            json!({"action":"login","clientId":"claude"}),
            json!({"action":"remove","id":"test","path":"/some/profile"}),
            json!({"action":"reorder","revision":0,"ids":[],"path":"/some/profile"}),
        ] {
            action.body = body.to_string();
            assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 400);
        }
    }

    #[test]
    fn client_accounts_paired_phone_reorders_the_desktop_registry() {
        let store = temp_store("client-account-phone-order");
        crate::client_accounts::seed_phone_route_registry(&store);
        let host = Arc::new(DirectHost { store: store.clone(), wait: WaitState::default(), mirror: None });
        let port = spawn_server(&enabled_state("fixture-phone-key"), host);
        let path = "/api/client-accounts?k=fixture-phone-key";
        let request = |body| http(port, "POST", path, Some(body));
        let (status, before) = request(json!({"action":"list"}));
        assert_eq!(status, 200, "{before}");
        let [a, b, c] = std::array::from_fn(|index| before["accounts"][index]["id"].as_str().unwrap());
        assert_eq!(before["activeId"], a);
        let (status, saved) = request(json!({"action":"reorder","revision":before["revision"],"ids":[c,b]}));
        assert_eq!(status, 200, "{saved}");
        assert_eq!(saved["revision"].as_u64(), before["revision"].as_u64().map(|revision| revision + 1));
        assert_eq!(saved["activeId"], a);
        assert_eq!(saved["accounts"][1]["id"], c);
        assert_eq!(saved["accounts"][2]["id"], b);

        let desktop = || crate::client_accounts::handle(&store, json!({"action":"list"}), true).unwrap();
        assert_eq!(desktop(), saved);
        let (status, conflict) = request(json!({"action":"reorder","revision":before["revision"],"ids":[b,c]}));
        assert_eq!(status, 409, "{conflict}");
        assert!(conflict["error"].as_str().unwrap().contains("账号列表已改变"));
        assert_eq!(desktop(), saved);
        std::fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    #[ignore = "Run tools/claude-client-accounts-fixture.cjs with disposable CLI and ACP processes"]
    fn client_accounts_claude_switch_binds_native_sessions() {
        use crate::client_accounts::claude::SESSION_ACCOUNT;
        use crate::platforms::acp_cli::{self, CLAUDE_SPEC};
        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) { acp_cli::stop_claude_fixture_runtimes(); }
        }
        let _cleanup = Cleanup;
        let dir = std::path::PathBuf::from(std::env::var_os("LINGER_CLAUDE_ACCOUNT_FIXTURE_ROOT").unwrap());
        assert!(dir.file_name().unwrap().to_string_lossy().starts_with("linger-claude-client-accounts-"));
        assert!(same_file::is_same_file(dir.parent().unwrap(), std::env::temp_dir()).unwrap());
        let store = Arc::new(Store::load(dir.join("store")));
        let wait = WaitState::default();
        let state = enabled_state("claude-fixture-pairing");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost { store: store.clone(), wait: wait.clone(), mirror: None });
        let desktop = |request| crate::client_accounts::handle(&store, request, true).unwrap();
        let list = || desktop(json!({"clientId":"claude","action":"list"}));
        let phone = |body: Value| {
            let mut req = request("POST", "/api/client-accounts", "k=claude-fixture-pairing");
            req.body = body.to_string();
            let Dispatch::Response(response) = dispatch(&state, &host, &req, Transport::Local) else {
                panic!("expected an account API response");
            };
            (response.status, serde_json::from_slice::<Value>(&response.body).unwrap())
        };
        let select = |id: &Value, revision: &Value| json!({"clientId":"claude","action":"select","id":id,"revision":revision});
        let create = || crate::commands::open_claude_session(&store, &wait, dir.join("project").to_str().unwrap(), None, None, None)
            .unwrap()["sessionId"].as_str().unwrap().to_owned();
        let binding = |store: &Store, id: &str| store.read(|data| {
            data.sessions.sessions.iter().find(|row| row.id == id).unwrap()
                .extra.get(SESSION_ACCOUNT).cloned().unwrap_or(Value::Null)
        });
        let runtime_for = |store: &Arc<Store>, id: &str| {
            let runtime = acp_cli::runtime_for_session(&CLAUDE_SPEC, store, id).unwrap();
            runtime.attach_test_store(store.clone());
            runtime
        };
        let settled = |store: &Store, wait: &WaitState, id: &str, reply: &str, count| {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let replies = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id)
                    .unwrap().messages.iter().filter(|msg| msg.role == "assistant" && msg.body.starts_with(reply)).count());
                if replies == count && !wait.is_replying(id) { return; }
                assert!(std::time::Instant::now() < until, "{id}: expected {count} replies starting with {reply}, received {replies}");
                thread::sleep(Duration::from_millis(20));
            }
        };
        let send = |store: &Store, wait: &WaitState, id: &str, text: &str| {
            crate::commands::resolve_or_resume_and_append(store, wait, &crate::autochat::LingerBridge::default(),
                id, text.into(), Vec::new())
        };

        let legacy = create();
        assert!(binding(&store, &legacy).is_null());
        let version_file = dir.join("cli-version");
        std::fs::write(&version_file, "2.1.325").unwrap();
        let old_cli = crate::client_account_commands::run_login(&store, crate::client_accounts::Client::Claude);
        assert!(old_cli.unwrap_err().contains("2.1.326"));
        assert!(!store.dir().join("claude-login-profiles").exists());
        std::fs::remove_file(version_file).unwrap();
        crate::client_account_commands::run_login(&store, crate::client_accounts::Client::Claude).unwrap();
        let first = list();
        assert!(first["activeId"].is_null());
        let a = first["accounts"][0]["id"].clone();
        let b_directory = dir.join("Account B");
        let registered = desktop(json!({"clientId":"claude","action":"register","revision":first["revision"],"path":b_directory}));
        let b = &registered["accounts"][1]["id"];
        let active_a = desktop(select(&a, &registered["revision"]));
        let a_session = create();
        let a_runtime = runtime_for(&store, &a_session);
        assert_eq!(binding(&store, &a_session), a);
        assert_eq!(send(&store, &wait, &a_session, "first on A").unwrap(), true);
        settled(&store, &wait, &a_session, "reply from A", 1);

        let mismatch_file = b_directory.join("wrong-agent-account");
        std::fs::write(&mismatch_file, "").unwrap();
        let choose_b = select(b, &active_a["revision"]);
        let (status, rejected) = phone(choose_b.clone());
        assert_eq!(status, 409);
        assert!(rejected["error"].as_str().unwrap().contains("执行进程未确认"));
        assert_eq!(list(), active_a);
        std::fs::remove_file(mismatch_file).unwrap();
        let admitted = std::cell::Cell::new(false);
        let revoked = crate::client_accounts::handle_checked(&store, choose_b.clone(), false, || {
            if admitted.replace(true) { Err("配对已变化".into()) } else { Ok(()) }
        });
        assert_eq!(revoked.unwrap_err(), "配对已变化");
        assert_eq!(list(), active_a);
        let (status, switched) = phone(choose_b.clone());
        assert_eq!(status, 200, "{switched}");
        assert_eq!(switched["activeId"], *b);
        assert_eq!(switched, list());
        assert_eq!(phone(choose_b).0, 409, "stale revision must not write");
        assert!(desktop(json!({"action":"list"}))["accounts"].as_array().unwrap().is_empty());
        assert!(!switched.to_string().contains("directory"));

        let b_session = create();
        let b_runtime = runtime_for(&store, &b_session);
        assert_eq!(binding(&store, &b_session), *b);
        assert!(!Arc::ptr_eq(&a_runtime, &b_runtime));
        assert!(Arc::ptr_eq(&a_runtime, &acp_cli::runtime_for_id(&a_session).unwrap()));
        assert_eq!(send(&store, &wait, &a_session, "follow-up on A").unwrap(), true);
        assert_eq!(send(&store, &wait, &b_session, "first on B").unwrap(), true);
        runtime_for(&store, &legacy);
        assert_eq!(send(&store, &wait, &legacy, "existing CLI profile").unwrap(), true);
        settled(&store, &wait, &a_session, "reply from A", 2);
        settled(&store, &wait, &b_session, "reply from B", 1);
        settled(&store, &wait, &legacy, "reply from legacy", 1);

        assert_eq!(send(&store, &wait, &a_session, "hold-for-stop").unwrap(), true);
        let until = std::time::Instant::now() + Duration::from_secs(3);
        let held = dir.join(format!("held-{}", a_session.strip_prefix(CLAUDE_SPEC.prefix).unwrap()));
        while !held.is_file() {
            assert!(std::time::Instant::now() < until);
            thread::sleep(Duration::from_millis(10));
        }
        crate::autochat::session_stop::stop_session_inner(&wait, &crate::autochat::LingerBridge::default(), &a_session).unwrap();
        assert!(a_runtime.outgoing().iter().any(|line| line.contains("session/cancel")));
        assert!(!b_runtime.outgoing().iter().any(|line| line.contains("session/cancel")));

        store.op_append_message(&a_session, "user".into(), "recover on A".into(), true).unwrap();
        acp_cli::stop_claude_fixture_runtimes();
        let restored = Arc::new(Store::load(store.dir().to_owned()));
        let wait = WaitState::default();
        let restored_a = runtime_for(&restored, &a_session);
        assert!(!Arc::ptr_eq(&restored_a, &a_runtime));
        assert_eq!(binding(&restored, &a_session), a);
        assert_eq!(binding(&restored, &b_session), *b);
        acp_cli::resume_trailing_user_turn(&restored, &wait);
        settled(&restored, &wait, &a_session, "reply from A", 3);
        assert!(restored_a.outgoing().iter().any(|line| line.contains("session/load")));

        std::fs::write(b_directory.join("account.json"), json!({
            "email":"a@example.invalid","orgId":"fixture-a","orgName":"A"
        }).to_string()).unwrap();
        let error = send(&restored, &wait, &b_session, "must not reach the other login").unwrap_err();
        assert!(error.contains("登录身份已变化"), "{error}");
    }

    #[test]
    fn chatgpt_reset_routes_require_pairing_and_validate_the_exact_request() {
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: temp_store("chatgpt-reset-routes"), wait: WaitState::default(), mirror: None,
        });
        let path = "/api/chatgpt/reset-credits/consume";
        let mut action = request("POST", path, "relayAuth=1");
        action.body = json!({"requestId":"fixture"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 401);
        action.query = "k=secret".into();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 409);
        action.body = json!({"requestId":"fixture","creditId":"substituted"}).to_string();
        assert_eq!(status_of(dispatch(&state, &host, &action, Transport::Local)), 400);
        let get = request("GET", "/api/chatgpt/reset-credits/requests", "k=secret");
        assert_eq!(status_of(dispatch(&state, &host, &get, Transport::Local)), 409);
        let previous = state.reset_pairing().unwrap();
        state.configure_checked(true, "new-key".into()).unwrap();
        assert!(state.with_reset_pairing::<()>(&previous, None, || panic!("old pairing dispatched")).is_err());
        assert!(state.with_reset_pairing(&state.reset_pairing().unwrap(), None, || Ok("current")).is_ok());
    }

    #[test]
    fn team_task_mobile_routes_require_transport_auth_and_serve_exact_assets() {
        let state=enabled_state("secret");
        let host:Arc<dyn MobileHost>=Arc::new(DirectHost{store:temp_store("team-task-auth"),wait:WaitState::default(),mirror:None});
        for method in ["GET","POST"] {
            for query in ["","k=wrong","relayAuth=1"] {
                assert_eq!(status_of(dispatch(&state,&host,&request(method,"/api/dev-teams",query),Transport::Local)),401,"{method} {query}");
            }
            assert_eq!(status_of(dispatch(&state,&host,&request(method,"/api/dev-teams","k=secret"),Transport::Local)),409,"authenticated requests reach the unavailable test host, not a native worker");
            assert_eq!(status_of(dispatch(&state,&host,&request(method,"/api/dev-teams","relayAuth=1"),Transport::Relay)),409,"only trusted relay transport accepts relayAuth");
        }
        for (path,mime) in [("/dev-teams.js","text/javascript"),("/dev-teams.css","text/css")] {
            match dispatch(&state,&host,&request("GET",path,""),Transport::Relay) {
                Dispatch::Response(response)=>{assert_eq!(response.status,200);assert!(response.content_type.starts_with(mime));assert!(!response.body.is_empty());},
                _=>panic!("team assets must be static responses"),
            }
        }
        assert_eq!(status_of(dispatch(&state,&host,&request("GET","/dev-teams/private.json",""),Transport::Relay)),401,"unknown private paths still require authentication first");
        assert_eq!(status_of(dispatch(&state,&host,&request("GET","/dev-teams/private.json","relayAuth=1"),Transport::Relay)),404,"authentication must not turn the exact asset allowlist into a directory prefix");
    }

    #[test]
    fn the_pair_page_is_local_only_while_everything_else_is_transport_agnostic() {
        let store = temp_store("dispatch-transport");
        let state = enabled_state("secret");
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store,
            wait: WaitState::default(),
            mirror: None,
        });

        // 配对页会把局域网地址连 token 一起吐出来：本地 200，经中继 404（token 对也不给）。
        let pair = request("GET", "/pair", "k=secret");
        assert_eq!(
            status_of(dispatch(&state, &host, &pair, Transport::Local)),
            200
        );
        assert_eq!(
            status_of(dispatch(&state, &host, &pair, Transport::Relay)),
            404
        );

        // 其余路由两条传输一致：静态页免 token，API 要 token，SSE 交回给调用方。
        let index = request("GET", "/", "");
        assert_eq!(
            status_of(dispatch(&state, &host, &index, Transport::Relay)),
            200
        );
        let unauth = request("GET", "/api/state", "");
        assert_eq!(
            status_of(dispatch(&state, &host, &unauth, Transport::Relay)),
            401
        );
        let auth = request("GET", "/api/state", "k=secret");
        assert_eq!(
            status_of(dispatch(&state, &host, &auth, Transport::Relay)),
            200
        );
        // 局域网带 relayAuth 但不带 k，仍然 401。中继传输认 relayAuth=1，不再要求桌面 token。
        let local_spoof = request("GET", "/api/state", "relayAuth=1");
        assert_eq!(
            status_of(dispatch(&state, &host, &local_spoof, Transport::Local)),
            401
        );
        let relayed = request("GET", "/api/state", "relayAuth=1");
        assert_eq!(
            status_of(dispatch(&state, &host, &relayed, Transport::Relay)),
            200
        );
        let relay_pair = request("GET", "/pair", "relayAuth=1");
        assert_eq!(
            status_of(dispatch(&state, &host, &relay_pair, Transport::Relay)),
            404
        );

        let events = request("GET", "/api/events", "k=secret&client=phone-r&view=s1");
        match dispatch(&state, &host, &events, Transport::Relay) {
            Dispatch::Sse { client_id, view, .. } => {
                assert_eq!(client_id, "phone-r");
                assert_eq!(view.as_deref(), Some("s1"));
            }
            Dispatch::Response(r) => panic!("events should hand off to SSE, got {}", r.status),
        }

        // 软停对两条传输同样生效。
        state.configure(false, "secret".into());
        assert_eq!(
            status_of(dispatch(&state, &host, &index, Transport::Relay)),
            403
        );
        assert_eq!(
            status_of(dispatch(&state, &host, &index, Transport::Local)),
            403
        );
    }

    // ---- 过程镜像（步 4）----

    fn mirror_runtime() -> (
        Arc<crate::mirror::MirrorRuntime>,
        Arc<crate::mirror::store::testing::FakeBubbles>,
    ) {
        let source = Arc::new(crate::mirror::store::testing::FakeBubbles::default());
        (
            Arc::new(crate::mirror::MirrorRuntime::new(source.clone())),
            source,
        )
    }

    #[test]
    fn mirror_frames_reach_only_the_phone_that_subscribed() {
        let store = temp_store("mirror-route");
        let wait = WaitState::default();
        let (runtime, source) = mirror_runtime();
        source.insert(
            "c1",
            "b1",
            json!({
                "type": 2, "capabilityType": 30, "createdAt": "2026-08-12T00:00:00.000Z",
                "thinking": { "text": "想一想", "signature": "s" },
                "thinkingDurationMs": 100,
            }),
        );
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: Some(runtime.clone()),
            }),
        );

        let mut watcher = open_sse(port, "secret", "phone-a", None);
        let mut other = open_sse(port, "secret", "phone-b", None);
        let _ = next_event(&mut watcher);
        let _ = next_event(&mut other);

        // 订阅那一下要拿到全量快照（认得出那一步思考）。
        let (status, snapshot) = http(
            port,
            "POST",
            "/api/mirror/subscribe?k=secret&client=phone-a",
            Some(json!({ "composerId": "c1" })),
        );
        assert_eq!(status, 200);
        assert_eq!(snapshot["composerId"], "c1");
        assert_eq!(snapshot["totalSteps"], 1);
        assert_eq!(runtime.subscribed(), vec!["c1".to_string()]);

        // 广播一帧镜像：订了的收 mirror；没订的什么都不收——
        // 用「它的下一条是 state 而不是 mirror」来验证。
        state.broadcast_mirror(&json!({ "composerId": "c1", "order": [], "steps": [] }));
        state.broadcast_state(&store, &wait);
        let (event, frame) = next_event(&mut watcher);
        assert_eq!(event, "mirror");
        assert_eq!(frame["composerId"], "c1");
        let (event, _) = next_event(&mut other);
        assert_eq!(event, "state", "没订阅的手机不该收到镜像帧");

        assert_eq!(next_event(&mut watcher).0, "state");
        let reset = json!({ "composerId": "c1", "retired": true, "order": [], "steps": [] });
        runtime.forget("c1");
        state.retire_mirror("c1", &reset);
        state.broadcast_mirror(&json!({ "composerId": "c1", "steps": [{ "text": "late output" }] }));
        state.broadcast_state(&store, &wait);
        assert_eq!(next_event(&mut watcher), ("mirror".into(), reset));
        assert_eq!(next_event(&mut watcher).0, "state", "退休后的镜像帧不再转发");

        // 没连 SSE 就来订 → 404：记不了账，断线时也就退不了订。
        let (status, _) = http(
            port,
            "POST",
            "/api/mirror/subscribe?k=secret&client=ghost",
            Some(json!({ "composerId": "c1" })),
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn a_phone_disconnect_unsubscribes_it_from_the_runtime_but_not_the_desktop() {
        let store = temp_store("mirror-drop");
        let wait = WaitState::default();
        let (runtime, _source) = mirror_runtime();
        // 桌面也在看 c1（订阅者身份照桌面的 `<窗口 label>:<来源>` 约定）。
        runtime.subscribe("c1", "main:chat");

        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: Some(runtime.clone()),
            }),
        );

        let mut phone = open_sse(port, "secret", "phone-a", None);
        let _ = next_event(&mut phone);
        for composer in ["c1", "c2"] {
            let (status, _) = http(
                port,
                "POST",
                "/api/mirror/subscribe?k=secret&client=phone-a",
                Some(json!({ "composerId": composer })),
            );
            assert_eq!(status, 200);
        }
        assert_eq!(
            runtime.subscribed(),
            vec!["c1".to_string(), "c2".to_string()]
        );

        // 手机断线：独占的 c2 停掉，桌面还看着的 c1 留下。
        drop(phone);
        for _ in 0..100 {
            state.broadcast_state(&store, &wait);
            if state.client_count() == 0 && runtime.subscribed() == vec!["c1".to_string()] {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(state.client_count(), 0);
        assert_eq!(
            runtime.subscribed(),
            vec!["c1".to_string()],
            "桌面的订阅不能被手机断线带走"
        );

        // 显式退订也要把 runtime 的账消掉。
        let mut phone = open_sse(port, "secret", "phone-a", None);
        let _ = next_event(&mut phone);
        http(
            port,
            "POST",
            "/api/mirror/subscribe?k=secret&client=phone-a",
            Some(json!({ "composerId": "c3" })),
        );
        http(
            port,
            "POST",
            "/api/mirror/unsubscribe?k=secret&client=phone-a",
            Some(json!({ "composerId": "c3" })),
        );
        assert_eq!(runtime.subscribed(), vec!["c1".to_string()]);
    }

    #[test]
    fn a_reconnect_supersedes_and_a_dead_phone_gets_cleaned_up() {
        let store = temp_store("reconnect");
        let wait = WaitState::default();
        let state = enabled_state("secret");
        let port = spawn_server(
            &state,
            Arc::new(DirectHost {
                store: store.clone(),
                wait: wait.clone(),
                mirror: None,
            }),
        );

        let first = open_sse(port, "secret", "phone-1", None);
        let mut second = open_sse(port, "secret", "phone-1", None);
        let _ = next_event(&mut second);
        assert_eq!(state.client_count(), 1, "同名重连是顶替，不是并存");

        // 旧连接线程退出时代际对不上，不能把新连接摘掉。
        drop(first);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(state.client_count(), 1);

        // 新连接断掉：广播时写不动，线程退出并清账。
        drop(second);
        store
            .op_append_message("s1", "assistant".into(), "x".into(), true)
            .unwrap();
        for _ in 0..100 {
            state.broadcast_state(&store, &wait);
            if state.client_count() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(state.client_count(), 0, "断了的手机要从客户端表里消失");
    }

    #[test]
    fn lan_qr_skips_a_tun_default_route_for_a_physical_nic() {
        let physical = vec![LanCandidate {
            ip: "192.168.16.5".into(),
            index: 12,
            dhcp: true,
        }];
        assert_eq!(
            choose_lan_ip(Some("172.18.0.1"), &physical).as_deref(),
            Some("192.168.16.5")
        );
    }

    #[test]
    fn lan_qr_keeps_the_route_when_it_is_already_physical() {
        let physical = vec![
            LanCandidate {
                ip: "192.168.16.5".into(),
                index: 12,
                dhcp: true,
            },
            LanCandidate {
                ip: "10.0.0.8".into(),
                index: 4,
                dhcp: true,
            },
        ];
        assert_eq!(
            choose_lan_ip(Some("10.0.0.8"), &physical).as_deref(),
            Some("10.0.0.8")
        );
    }

    #[test]
    fn lan_qr_prefers_dhcp_when_several_physical_nics_are_up() {
        let physical = vec![
            LanCandidate {
                ip: "192.168.40.1".into(),
                index: 19,
                dhcp: false,
            },
            LanCandidate {
                ip: "192.168.16.5".into(),
                index: 12,
                dhcp: true,
            },
        ];
        assert_eq!(
            choose_lan_ip(Some("172.18.0.1"), &physical).as_deref(),
            Some("192.168.16.5")
        );
    }

    #[test]
    fn lan_qr_falls_back_to_the_route_when_no_physical_nic_is_up() {
        assert_eq!(
            choose_lan_ip(Some("10.1.2.3"), &[]).as_deref(),
            Some("10.1.2.3")
        );
        assert_eq!(choose_lan_ip(Some("127.0.0.1"), &[]), None);
        assert_eq!(choose_lan_ip(Some("169.254.1.2"), &[]), None);
        assert_eq!(choose_lan_ip(None, &[]), None);
    }
    fn managed_fixture(id:&str,generation:u64,key:&str)->crate::account_vault::VaultData{
        serde_json::from_value(json!({"schemaVersion":1,"revision":generation,"activeAccountId":id,"committedOperationId":null,"directPairing":{"credential":key,"generation":generation},"workspaceId":"managed-workspace","pendingActivation":null,"remoteIntent":null,"accounts":[{"id":id,"userId":format!("user-{id}"),"email":format!("{id}@test"),"label":"","credential":"desktop-session","status":"saved","lastUsedAt":1,"lastValidatedAt":1}]})).unwrap()
    }
    #[test]
    fn account_migration_preserves_legacy_queue_content_and_unknown_deliveries() {
        let store = temp_store("legacy-account-queue");
        std::fs::create_dir_all(store.dir()).unwrap();
        let images = json!([{"name":"kept.png","mimeType":"image/png","data":"complete-image-bytes"}]);
        let legacy = json!({"s1":[{"id":"legacy-q","deliveryId":"original-delivery","text":"only durable copy","images":images,"status":"queued","ts":7}],
            "s2":[{"id":"legacy-unknown","deliveryId":"original-unknown","text":"must only reconcile","status":"sending","ts":8}]});
        std::fs::write(store.dir().join(OUTBOX_FILE), legacy.to_string()).unwrap();
        let state = enabled_state("key-a");
        state.set_persist_dir(store.dir());
        state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        let item = state.outbox_delivery("s1","original-delivery").unwrap();
        assert_eq!(item.owner,"a:1");
        assert_eq!(item.text,"only durable copy");
        assert_eq!(json!(item.images), images);
        assert_eq!(item.status,"queued");
        assert_eq!(state.outbox_delivery("s2","original-unknown").unwrap().status,"unknown");
        let restored = enabled_state("key-a");
        restored.set_persist_dir(store.dir());
        restored.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        assert_eq!(restored.outbox_delivery("s1","original-delivery").unwrap(),item);
        assert_eq!(restored.outbox_delivery("s2","original-unknown").unwrap().status,"unknown");
        std::fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn account_migration_archives_unowned_content_after_an_identity_change() {
        let store = temp_store("ambiguous-legacy-queue");
        std::fs::create_dir_all(store.dir()).unwrap();
        let legacy = json!({"s1":[{"id":"legacy-q","text":"must not become B's send","images":[{"data":"original-image"}],"ts":7}]});
        std::fs::write(store.dir().join(OUTBOX_FILE),legacy.to_string()).unwrap();
        let state = enabled_state("key-b");
        state.set_persist_dir(store.dir());
        state.install_account(&managed_fixture("b",2,"key-b")).unwrap();
        assert_eq!(state.outbox_len("s1"),0);
        let document:Value = serde_json::from_slice(&std::fs::read(store.dir().join(OUTBOX_FILE)).unwrap()).unwrap();
        assert_eq!(document["_legacyOutbox"],legacy);
        let restored = enabled_state("key-b");
        restored.set_persist_dir(store.dir());
        restored.install_account(&managed_fixture("b",2,"key-b")).unwrap();
        assert_eq!(restored.outbox_len("s1"),0);
        assert_eq!(restored.inner.lock().unwrap().legacy_outbox,legacy);
        std::fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn account_migration_failed_write_keeps_legacy_content_retryable() {
        let store = temp_store("legacy-queue-write-failure");
        std::fs::create_dir_all(store.dir()).unwrap();
        let legacy = json!({"s1":[{"id":"legacy-q","text":"retry me intact","ts":1}]});
        std::fs::write(store.dir().join(OUTBOX_FILE),legacy.to_string()).unwrap();
        let blocked = store.dir().join(OUTBOX_FILE).with_extension("json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        let state = enabled_state("key-a");
        state.set_persist_dir(store.dir());
        assert!(state.install_account(&managed_fixture("a",1,"key-a")).is_err());
        assert!(state.outbox_delivery("s1","legacy-q").unwrap().owner.is_empty());
        assert_eq!(state.inner.lock().unwrap().legacy_outbox,legacy);
        std::fs::remove_dir(blocked).unwrap();
        state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        assert_eq!(state.outbox_delivery("s1","legacy-q").unwrap().owner,"a:1");
        std::fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test] fn account_cutover_rejects_old_direct_keys_workspace_and_relay_generations(){
        use std::sync::atomic::AtomicUsize;
        let calls=Arc::new(AtomicUsize::new(0));let sent=calls.clone();
        let host:Arc<dyn MobileHost>=Arc::new(ChatgptOutboxHost{send:Box::new(move|_,_|{sent.fetch_add(1,Ordering::SeqCst);Ok(json!(true))})});
        let state=enabled_state("key-a");state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        let mut request=request("POST","/api/reply","k=key-a&workspaceId=other&generation=1");request.body=json!({"sessionId":"s1","text":"fixture","queue":false}).to_string();
        assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),409);assert_eq!(calls.load(Ordering::SeqCst),0);
        request.query="k=key-a&workspaceId=managed-workspace&generation=1".into();assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),200);assert_eq!(calls.load(Ordering::SeqCst),1);
        state.pause_account();assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),503);
        state.install_account(&managed_fixture("b",2,"key-b")).unwrap();state.configure(true,"key-b".into());assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),401);
        request.query="k=key-b&workspaceId=managed-workspace&generation=1".into();assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),409);assert_eq!(calls.load(Ordering::SeqCst),1);
        state.pause_account();state.install_account(&managed_fixture("a",3,"key-a-new")).unwrap();state.configure(true,"key-a-new".into());
        request.query="k=key-a&workspaceId=managed-workspace&generation=3".into();assert_eq!(status_of(dispatch(&state,&host,&request,Transport::Local)),401);
        {state.inner.lock().unwrap().relay.generation=10;}
        request.query="relayAuth=1&workspaceId=managed-workspace&generation=3".into();assert_eq!(status_of(dispatch_relay(&state,&host,&request,9)),409);assert_eq!(calls.load(Ordering::SeqCst),1);
    }
    #[test] fn account_queue_cancellation_and_unknown_receipts_survive_return_and_restart(){
        let store=temp_store("account-owned-queue");let state=enabled_state("key-a");state.set_persist_dir(store.dir());state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        state.enqueue_outbox_with_delivery("s1","queued A",&[],Some("account-queued-a")).unwrap();
        let body=json!({"sessionId":"s1","text":"uncertain"});assert_eq!(state.reserve_delivery("s1","account-unknown-a",&body).unwrap(),None);
        state.pause_account();state.install_account(&managed_fixture("b",2,"key-b")).unwrap();assert_eq!(state.outbox_len("s1"),0);assert_eq!(state.retired_delivery("s1","account-queued-a"),None);
        let restored=enabled_state("key-a-new");restored.set_persist_dir(store.dir());restored.install_account(&managed_fixture("a",3,"key-a-new")).unwrap();
        assert_eq!(restored.retired_delivery("s1","account-queued-a").as_deref(),Some("cancelled"));assert_eq!(restored.reserve_delivery("s1","account-unknown-a",&body).unwrap().as_deref(),Some("reserved"));
        assert!(restored.reserve_delivery("s1","account-unknown-a",&json!({"sessionId":"s1","text":"different"})).is_err());assert_eq!(restored.outbox_len("s1"),0);std::fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test] fn account_cutover_filters_push_targets_again_at_delivery(){
        use std::sync::atomic::AtomicUsize;
        struct Transport(AtomicUsize);impl push::PushTransport for Transport{fn send(&self,_:&push::PushRequest)->Result<u16,String>{self.0.fetch_add(1,Ordering::SeqCst);Ok(201)}}
        let store=temp_store("account-push-owner");let state=enabled_state("key-a");state.set_persist_dir(store.dir());state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        let mut subscription=push::fixtures::subscription_body("account");subscription["userId"]=json!("user-a");subscription["workspaceId"]=json!("managed-workspace");subscription["bindingGeneration"]=json!("binding-a");state.push_subscribe("phone",&subscription).unwrap();
        let targets={let inner=state.inner.lock().unwrap();MobileState::push_targets_for_turn(&inner)};assert_eq!(targets.len(),1);
        state.pause_account();state.install_account(&managed_fixture("b",2,"key-b")).unwrap();
        let transport=Transport(AtomicUsize::new(0));let report=state.push_deliver_now(b"{}",None,&targets,&transport,"fixture");assert_eq!(report.sent,0);assert_eq!(transport.0.load(Ordering::SeqCst),0);std::fs::remove_dir_all(store.dir()).unwrap();
    }
    #[test]
    fn account_push_unsubscribe_rejects_late_binding_and_other_clients() {
        let store = temp_store("account-unsubscribe-binding");
        let state = enabled_state("key-a");
        state.set_persist_dir(store.dir());
        state.install_account(&managed_fixture("a",1,"key-a")).unwrap();
        let mut body = push::fixtures::subscription_body("binding-race");
        body["userId"]=json!("user-a");body["workspaceId"]=json!("managed-workspace");body["bindingGeneration"]=json!("binding-old");
        state.push_subscribe("phone-a",&body).unwrap();
        let mut replacement = body.clone();replacement["bindingGeneration"]=json!("binding-new");
        state.push_subscribe("phone-a",&replacement).unwrap();
        assert!(state.push_unsubscribe_owned("phone-a",&body).is_err());
        assert!(state.push_unsubscribe_owned("another-phone",&replacement).is_err());
        let mut wrong = replacement.clone();wrong["userId"]=json!("user-b");
        assert!(state.push_unsubscribe_owned("phone-a",&wrong).is_err());
        assert!(state.push_subscribed("phone-a"));
        assert!(state.push_unsubscribe_owned("phone-a",&replacement).unwrap());
        assert!(!state.push_subscribed("phone-a"));
        assert!(!state.push_unsubscribe_owned("phone-a",&replacement).unwrap());
        std::fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn account_push_resubscribe_does_not_restart_a_delivered_notice() {
        use crate::session_autonomy::{Goal, Mode, Phase, Repository};

        let dir = temp_dir("autonomy-push-rebind");
        let state = enabled_state("key-a");
        state.set_persist_dir(&dir);
        state.install_account(&managed_fixture("a", 1, "key-a")).unwrap();
        let mut original = push::fixtures::subscription_body("before-switch");
        original["userId"] = json!("user-a");
        original["workspaceId"] = json!("managed-workspace");
        original["bindingGeneration"] = json!("old-binding");
        state.push_subscribe("phone-a", &original).unwrap();
        let (first, _) = state.autonomy_push_targets().pop().unwrap();

        let mut repo = Repository::open(&dir.join("session_autonomy.db")).unwrap();
        let goal = Goal::new("goal", "chatgpt-account", "thread", "original task").unwrap();
        repo.create("create-goal", &goal).unwrap();
        let goal = repo.set_mode(&goal.id, goal.control_revision, Mode::Unattended).unwrap();
        repo.transition(&goal.id, goal.generation, Phase::Ready).unwrap();
        repo.transition(&goal.id, goal.generation, Phase::NeedsInput).unwrap();
        let notice = repo.pending_notices(now_ms()).unwrap().pop().unwrap();
        let id = notice["id"].as_str().unwrap();
        repo.mobile_notice_targets(id, 1, std::slice::from_ref(&first)).unwrap();
        repo.finish_mobile_notice(id, 1, &first.binding_key, "accepted").unwrap();
        repo.finish_notice(id, 1, now_ms(), None, false).unwrap();

        assert!(state.push_unsubscribe_owned("phone-a", &original).unwrap());
        let mut rebound = push::fixtures::subscription_body("after-switch");
        rebound["userId"] = original["userId"].clone();
        rebound["workspaceId"] = original["workspaceId"].clone();
        rebound["bindingGeneration"] = json!("new-binding");
        state.push_subscribe("phone-a", &rebound).unwrap();
        let (second, _) = state.autonomy_push_targets().pop().unwrap();
        assert_eq!(first.recipient_key, second.recipient_key);
        assert_ne!(first.binding_key, second.binding_key);
        assert!(repo.pending_notices(now_ms()).unwrap().is_empty());

        drop(repo);
        std::fs::remove_dir_all(dir).unwrap();
    }

}
