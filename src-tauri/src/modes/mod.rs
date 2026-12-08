//! 玩法模式注册表。
//!
//! 把「模式 → 配置 schema → 运行参数 → 终态动作」串成一条查表链路：前端用
//! `list_modes` 拿到下拉项与表单描述，发起批次时把 `modeId` + `modeConfig` 带回来，
//! 后端按同一张表归一化配置、批次收尾时按同一张表触发终态钩子。新增玩法只需在
//! [`registry`] 里注册一项，编排层不动。
//!
//! 本模块只认 JSON，不依赖 `autochat`：谁把归一化后的配置翻译成运行参数，由调用方决定。

use std::fmt;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::refund::endpoint::DEFAULT_REQUEST_BODY;

/// 面板分块：哪一档摊开哪几块。与本模块是两张表，理由见 [`panel`] 的模块注释。
pub mod panel;

/// 自动对话：按节奏发完即止。
pub const MODE_NORMAL: &str = "normal";
/// 自动对话 + 重试：发完还要盯梢每个会话。
pub const MODE_RETRY: &str = "retry";
/// 对话退款：批次全部停靠后等 N 秒请求主线处理，撤销这批会话的用量扣费。
///
/// 它是 `55907d6` 那个 `custom_outcome` 槽位的实现体到位后的样子。槽位当初留白，
/// 是因为「实现体不在本仓」；现在在了（见 `crate::refund`），所以直接改回具名模式。
///
/// 它的配置全部标成 [`FieldPersistence::Backend`]：值只存后端的 `refund.json`，
/// 绝不随 `modeConfig` 落 `localStorage`——这条链要填的是 Cursor 账号登录态与卡密。
pub const MODE_REFUND: &str = "refund";

/// 甄别探针的默认文本。
///
/// **这句话的约束部分是功能的一部分，不是客套。** 收到它的那一端是个受
/// `.cursor/rules/` 约束的 agent，不拦着的话它可能先跑一串工具调用才回话——
/// 而甄别量的就是「这一次回话产生了多少用量」，工具调用会把判据搅浑。
pub const DEFAULT_PROBE_TEXT: &str =
    "只回一句话说明你是谁。不要调用任何工具，不要读写任何文件，不要执行任何命令。";

/// 表单控件类型。只做「够渲染一张表单」的最小描述，不预设条件显示与联动校验——
/// 多设计的能力都会在下一个真模式接进来时被推翻。
///
/// 还缺一支 `choice`（单选一组固定值）。退款模式的「线路」正是这种，现在只能由它
/// 自己那一块渲染成段控——那是这张 schema 目前唯一表达不了的东西，值得单独记一笔。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Number,
    Bool,
    /// 单行文本。
    Text,
    /// 机密单行文本：控件要遮起来，值也不许随 `modeConfig` 落盘（见 [`FieldPersistence`]）。
    Secret,
}

impl FieldKind {
    fn as_str(self) -> &'static str {
        match self {
            FieldKind::Number => "number",
            FieldKind::Bool => "bool",
            FieldKind::Text => "text",
            FieldKind::Secret => "secret",
        }
    }
}

/// 这个字段的值存在哪。
///
/// 加它是因为 schema 原先只描述「长什么样」，不描述「存哪」，于是像退款那样
/// 必须存后端的配置就只能整块躲开 schema——注册表里留一个空 `fields` 加一句注释，
/// 而注释拦不住任何人。现在这件事进了契约，两侧都能照它强制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPersistence {
    /// 随 `modeConfig` 落前端 `localStorage`。绝大多数旋钮都是这种。
    Local,
    /// 只存后端，前端拿到的只有掩码或回显值。
    ///
    /// **[`normalize_config`] 会把这类键从 `modeConfig` 里丢掉**，所以前端就算写错了、
    /// 或者哪天被改坏了，机密也进不了 `localStorage`，更不会随载荷发回来。
    Backend,
}

impl FieldPersistence {
    fn as_str(self) -> &'static str {
        match self {
            FieldPersistence::Local => "local",
            FieldPersistence::Backend => "backend",
        }
    }
}

/// 一个配置项：够前端渲染一个控件，也够后端校验一次取值。
#[derive(Debug, Clone)]
pub struct FieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub default: Value,
    /// 仅 [`FieldKind::Number`] 有意义
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub placeholder: Option<&'static str>,
    pub persistence: FieldPersistence,
}

impl FieldSpec {
    fn number(key: &'static str, label: &'static str, default: i64, min: i64, max: i64) -> Self {
        Self {
            key,
            label,
            kind: FieldKind::Number,
            default: json!(default),
            min: Some(min),
            max: Some(max),
            placeholder: None,
            persistence: FieldPersistence::Local,
        }
    }

    fn boolean(key: &'static str, label: &'static str, default: bool) -> Self {
        Self {
            key,
            label,
            kind: FieldKind::Bool,
            default: json!(default),
            min: None,
            max: None,
            placeholder: None,
            persistence: FieldPersistence::Local,
        }
    }

    fn text(key: &'static str, label: &'static str, placeholder: &'static str) -> Self {
        Self {
            key,
            label,
            kind: FieldKind::Text,
            default: json!(""),
            min: None,
            max: None,
            placeholder: Some(placeholder),
            persistence: FieldPersistence::Local,
        }
    }

    /// 带真默认值的文本项。
    ///
    /// 占位符只是灰字提示，用户不填拿到的是空串；有些文本项的默认值本身是功能的一部分
    /// （比如甄别探针那句「不要调用任何工具」的约束），空串会让功能失去正确性保障。
    /// 那种默认值属于契约，得在 schema 里说得出来。
    ///
    /// 唯一的用处是已停用的甄别探针文本那一格，所以眼下没人调。
    #[allow(dead_code)]
    fn text_default(
        key: &'static str,
        label: &'static str,
        placeholder: &'static str,
        default: &'static str,
    ) -> Self {
        Self {
            default: json!(default),
            ..Self::text(key, label, placeholder)
        }
    }

    fn secret(key: &'static str, label: &'static str, placeholder: &'static str) -> Self {
        Self {
            kind: FieldKind::Secret,
            // 机密**没有**「存前端」这个选项，所以这个构造函数直接把 persistence 定死，
            // 不给调用方留一个能填错的参数。
            persistence: FieldPersistence::Backend,
            ..Self::text(key, label, placeholder)
        }
    }

    /// 标成「只存后端」。机密之外，同一模式里跟机密存在一起的普通配置也用它——
    /// 让一个模式的配置分两处落盘，比它多存一个非机密字段更容易出错。
    fn backend(mut self) -> Self {
        self.persistence = FieldPersistence::Backend;
        self
    }

    fn to_json(&self) -> Value {
        json!({
            "key": self.key,
            "label": self.label,
            "kind": self.kind.as_str(),
            "default": self.default,
            "min": self.min,
            "max": self.max,
            "placeholder": self.placeholder,
            "persistence": self.persistence.as_str(),
        })
    }

    /// 把前端给的一个值收进 schema：类型对不上或缺失就回落默认值，数字夹到 min/max 之间。
    fn coerce(&self, supplied: Option<&Value>) -> Value {
        let Some(value) = supplied else {
            return self.default.clone();
        };
        match self.kind {
            FieldKind::Number => {
                match value.as_i64().or_else(|| value.as_f64().map(|f| f as i64)) {
                    Some(n) => json!(self.clamp(n)),
                    None => self.default.clone(),
                }
            }
            FieldKind::Bool => value
                .as_bool()
                .map(Value::from)
                .unwrap_or_else(|| self.default.clone()),
            FieldKind::Text | FieldKind::Secret => value
                .as_str()
                .map(Value::from)
                .unwrap_or_else(|| self.default.clone()),
        }
    }

    fn clamp(&self, n: i64) -> i64 {
        let n = self.min.map_or(n, |m| n.max(m));
        self.max.map_or(n, |m| n.min(m))
    }
}

/// 模式选中后走哪条编排入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeEntry {
    /// 复用既有自动对话编排，`with_retry` 决定是否盯梢重试。
    AutoChat { with_retry: bool },
    /// 槽位：批次照常跑，但终态动作的实现体不在本仓，
    /// [`on_batch_complete`] 只把摘要打出来给接手的人看形状。
    Slot { with_retry: bool },
}

impl ModeEntry {
    pub fn with_retry(self) -> bool {
        match self {
            ModeEntry::AutoChat { with_retry } | ModeEntry::Slot { with_retry } => with_retry,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModeDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub fields: Vec<FieldSpec>,
    pub entry: ModeEntry,
}

impl ModeDescriptor {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "description": self.description,
            // 面板顶上那个「普通会话 / 重试对话」开关要它：被某一档定死玩法时
            // （`panel::AppModeDescriptor::pinned_mode_id`），开关只该摆定死的那一个，
            // 而「定死的那个是普通还是重试」只有这里知道。前端拿 id 字符串猜不出来。
            "withRetry": self.entry.with_retry(),
            "fields": self.fields.iter().map(FieldSpec::to_json).collect::<Vec<_>>(),
        })
    }
}

/// 派发节奏，三个键与 `BatchPacing` 的字段一一对应。默认值即 `BatchPacing::default()`，
/// 所以前端不传 `modeConfig` 时归一化结果与今天的写死值逐字相同。
fn pacing_fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::number("launchDelayMs", "派发间隔（毫秒）", 800, 0, 10_000),
        FieldSpec::number("warmupMs", "链路预热（毫秒，0 关闭）", 0, 0, 60_000),
        FieldSpec::boolean("burst", "齐发（忽略间隔）", false),
    ]
}

/// 重试盯梢的三个旋钮，默认值即 `RetryCfg::default()` 的对应项。
fn retry_fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec::number(
            "retryIdleMs",
            "空闲多久判定要重发（毫秒）",
            1_500,
            0,
            600_000,
        ),
        FieldSpec::number(
            "composerStalledRetryMs",
            "生成停滞多久重发（毫秒）",
            45_000,
            1_000,
            600_000,
        ),
        FieldSpec::number("composerReviveMax", "单会话最多重试次数", 30, 0, 1_000),
    ]
}

pub fn registry() -> Vec<ModeDescriptor> {
    vec![
        ModeDescriptor {
            id: MODE_NORMAL,
            label: "自动对话",
            description: "按节奏批量创建会话并发送提示词，发完即止。",
            fields: pacing_fields(),
            entry: ModeEntry::AutoChat { with_retry: false },
        },
        ModeDescriptor {
            id: MODE_RETRY,
            label: "自动对话 + 重试",
            description: "在自动对话之上盯梢每个会话，卡住或异常时自动重发。",
            fields: {
                let mut fields = pacing_fields();
                fields.extend(retry_fields());
                fields
            },
            entry: ModeEntry::AutoChat { with_retry: true },
        },
        ModeDescriptor {
            id: MODE_REFUND,
            label: "对话退款",
            description: "批次照常跑，全部停靠后等设定的秒数请求主线处理，撤销这批会话的用量扣费。选中后在下方填登录凭证与卡密。",
            // 全是 Backend：机密自不必说，`enabled` / `delaySeconds` / 地址与参数也跟着
            // 放后端——让同一个模式的配置分两处落盘，比多存几个非机密字段更容易出错。
            //
            // 地址与参数是 `Text`，而参数那一格实际渲染成多行框：FieldKind 还没有
            // `textarea` 那一支，退款块本来就是手写的，控件由它自己挑。这张表在这里
            // 的职责是**文案的唯一来源**，不是控件形状的唯一来源。
            fields: vec![
                FieldSpec::boolean("enabled", "自动请求", false).backend(),
                FieldSpec::number("delaySeconds", "停靠后延迟几秒请求", 4, 0, 3600).backend(),
                FieldSpec::text(
                    "serviceUrl",
                    "退款 API 地址",
                    "https://…/api/v1/process",
                )
                .backend(),
                FieldSpec::text_default(
                    "requestBody",
                    "请求参数（JSON）",
                    "留空则用出厂那份",
                    DEFAULT_REQUEST_BODY,
                )
                .backend(),
                FieldSpec::text(
                    "manualToken",
                    "登录凭证",
                    "user_xxx::eyJ… 粘贴后自动保存",
                )
                .backend(),
                FieldSpec::secret("cardCode", "卡密", "粘贴卡密，自动保存"),
                // 用量甄别的四项跟着甄别段一起停用（2026-08-05，见
                // `screen::ScreenRuntime::chain`）。读 `screenEnabled` 的那句判断已经在
                // 注释里，留着这几格就是给设置页摆一个按了没反应的开关。
                // `refund.json` 里已存的值原样留着，恢复甄别时解开这一段即可。
                /*
                FieldSpec::boolean("screenEnabled", "退款后核对用量", false).backend(),
                FieldSpec::text_default(
                    "screenProbeText",
                    "甄别探针文本",
                    "留空则用默认约束文本",
                    DEFAULT_PROBE_TEXT,
                )
                .backend(),
                FieldSpec::number("screenReplyTimeoutSeconds", "等回复上限（秒）", 180, 10, 1800)
                    .backend(),
                FieldSpec::number("screenSettleSeconds", "用量稳定窗口（秒）", 7, 1, 120).backend(),
                */
            ],
            entry: ModeEntry::Slot { with_retry: false },
        },
    ]
}

pub fn find(mode_id: &str) -> Option<ModeDescriptor> {
    registry().into_iter().find(|m| m.id == mode_id)
}

/// 下拉与表单的数据源。键名 camelCase，与既有 progress 契约一致。
pub fn list_modes_json() -> Value {
    Value::Array(registry().iter().map(ModeDescriptor::to_json).collect())
}

/// 按模式 schema 归一化前端传来的 `modeConfig`：schema 里声明过的键做类型与范围校验，
/// 没声明的丢弃，缺的补默认值。**schema 是唯一契约**——归一化不另开解析口子，
/// 于是「表单上能填什么」与「后端认什么」不会各走各的。
///
/// [`FieldPersistence::Backend`] 的键**一律丢掉**，哪怕前端真的传了。这是那条
/// 「机密不落 localStorage」的强制点：约定靠注释守不住，但这里守得住——
/// 载荷里带了卡密也不会被采纳，于是也就没有任何理由把它写进 `modeConfig`。
///
/// 未知模式返回空表，调用方据此全部回落到自己的默认值。
pub fn normalize_config(mode_id: &str, raw: Option<&Value>) -> Map<String, Value> {
    let Some(mode) = find(mode_id) else {
        return Map::new();
    };
    let mut out = Map::new();
    for field in &mode.fields {
        if field.persistence == FieldPersistence::Backend {
            continue;
        }
        let supplied = raw.and_then(|v| v.get(field.key));
        out.insert(field.key.to_string(), field.coerce(supplied));
    }
    out
}

/// 批次终态摘要，交给模式的终态钩子。
#[derive(Debug, Clone, Default)]
pub struct BatchSummary {
    pub batch_id: String,
    pub total: usize,
    pub completed: usize,
    pub failed: usize,
    pub tasks: Vec<TaskSummary>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskSummary {
    pub id: String,
    pub title: String,
    pub status: String,
    pub composer_id: String,
    /// 这个任务当初真正派到的那个 SSE 客户端。
    ///
    /// 终态钩子里要对 composer 发命令（停止 / 删除）就得有它，而钩子那一刻重新
    /// `resolve_client` 是不行的：多窗口时可能挑到另一个窗口，命令就发错地方了。
    pub client_id: String,
    /// `false` = 只建会话不提交。这类任务照样进终态，但它没挂上 MCP，
    /// 终态动作要能把它和真正跑过的任务区分开。
    pub submit: bool,
    pub dispatched_at_ms: Option<i64>,
    pub mounted_at_ms: Option<i64>,
}

impl BatchSummary {
    /// 钩子实现体拿到的形状，键名与 progress 一致。
    pub fn to_json(&self) -> Value {
        json!({
            "batchId": self.batch_id,
            "total": self.total,
            "completed": self.completed,
            "failed": self.failed,
            "tasks": self.tasks.iter().map(|t| json!({
                "id": t.id,
                "title": t.title,
                "status": t.status,
                "composerId": t.composer_id,
                "clientId": t.client_id,
                "submit": t.submit,
                "dispatchedAtMs": t.dispatched_at_ms,
                "mountedAtMs": t.mounted_at_ms,
            })).collect::<Vec<_>>(),
        })
    }
}

/// 批次转 `done` 时的默认终态动作：两个内置模式什么都不做，槽位模式把摘要打出来。
pub fn on_batch_complete(mode_id: &str, summary: &BatchSummary) {
    if let Some(ModeEntry::Slot { .. }) = find(mode_id).map(|m| m.entry) {
        eprintln!(
            "[modes] 模式 {mode_id} 的终态动作尚无实现体，批次摘要：{}",
            summary.to_json()
        );
    }
}

type CompletionFn = dyn Fn(&str, &BatchSummary) + Send + Sync;

/// 终态钩子。生产环境固定是 [`on_batch_complete`]；测试注入自己的实现来断言触发时机。
#[derive(Clone)]
pub struct CompletionHook(Arc<CompletionFn>);

impl CompletionHook {
    pub fn new(f: impl Fn(&str, &BatchSummary) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub fn call(&self, mode_id: &str, summary: &BatchSummary) {
        (self.0)(mode_id, summary);
    }
}

impl Default for CompletionHook {
    fn default() -> Self {
        Self::new(on_batch_complete)
    }
}

impl fmt::Debug for CompletionHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CompletionHook")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_carries_the_two_built_ins_plus_the_refund_mode() {
        let ids: Vec<&str> = registry().iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![MODE_NORMAL, MODE_RETRY, MODE_REFUND]);

        // 内置两模式就是现状的显式化：只差一个 with_retry。
        assert_eq!(
            find(MODE_NORMAL).unwrap().entry,
            ModeEntry::AutoChat { with_retry: false }
        );
        assert_eq!(
            find(MODE_RETRY).unwrap().entry,
            ModeEntry::AutoChat { with_retry: true }
        );
        // 退款模式照常跑批次，区别只在终态动作。
        assert!(matches!(
            find(MODE_REFUND).unwrap().entry,
            ModeEntry::Slot { .. }
        ));
        // 退款的每一项都必须标成「只存后端」——漏一个就是一条明文落 localStorage 的路。
        for field in &find(MODE_REFUND).unwrap().fields {
            assert_eq!(
                field.persistence,
                FieldPersistence::Backend,
                "退款字段 {} 没标成只存后端",
                field.key
            );
        }
        assert!(find("nope").is_none());
    }

    #[test]
    fn a_secret_field_can_never_be_declared_as_locally_persisted() {
        // `secret()` 把 persistence 定死，不给调用方留一个能填错的参数。
        let card = FieldSpec::secret("cardCode", "卡密", "粘贴卡密");
        assert_eq!(card.kind, FieldKind::Secret);
        assert_eq!(card.persistence, FieldPersistence::Backend);

        // 全表扫一遍：任何模式里只要 kind 是 secret，就必须只存后端。
        for mode in registry() {
            for field in &mode.fields {
                if field.kind == FieldKind::Secret {
                    assert_eq!(
                        field.persistence,
                        FieldPersistence::Backend,
                        "{}.{} 是机密却标成了存前端",
                        mode.id,
                        field.key
                    );
                }
            }
        }
    }

    #[test]
    fn backend_persisted_keys_are_dropped_even_when_the_frontend_sends_them() {
        // 这条是「机密不落 localStorage」的强制点。约定靠注释守不住，这里守得住：
        // 前端就算写错了、或哪天被改坏了，卡密也进不了 modeConfig，
        // 更不会随下一次载荷发回来。
        let raw = json!({
            "cardCode": "CARD-SHOULD-NOT-SURVIVE",
            "manualToken": "user_01::jwt",
            "enabled": true,
            "delaySeconds": 30,
        });
        let normalized = normalize_config(MODE_REFUND, Some(&raw));
        assert!(
            normalized.is_empty(),
            "退款配置整块都该被丢掉，却留下了 {normalized:?}"
        );

        let serialized = serde_json::to_string(&normalized).unwrap();
        assert!(!serialized.contains("CARD-SHOULD-NOT-SURVIVE"));

        // 存前端的那些照旧收下——这道闸只挡 Backend，不是把归一化整个关掉。
        let normal = normalize_config(MODE_NORMAL, Some(&json!({ "launchDelayMs": 250 })));
        assert_eq!(normal["launchDelayMs"], 250);
    }

    #[test]
    fn text_and_secret_values_are_coerced_like_every_other_kind() {
        let field = FieldSpec::text("who", "谁", "填个名字");
        assert_eq!(field.coerce(Some(&json!("abc"))), json!("abc"));
        // 类型不对就回落默认值，与 number / bool 同一套规矩。
        assert_eq!(field.coerce(Some(&json!(7))), json!(""));
        assert_eq!(field.coerce(None), json!(""));
    }

    #[test]
    fn every_field_spec_is_renderable() {
        for mode in registry() {
            assert!(!mode.label.is_empty(), "{} 缺 label", mode.id);
            assert!(!mode.description.is_empty(), "{} 缺 description", mode.id);
            for field in &mode.fields {
                assert!(!field.key.is_empty(), "{} 有空 key", mode.id);
                assert!(
                    !field.label.is_empty(),
                    "{}.{} 缺 label",
                    mode.id,
                    field.key
                );
                if field.kind == FieldKind::Number {
                    let (min, max) = (field.min.unwrap(), field.max.unwrap());
                    assert!(min <= max, "{}.{} 的 min/max 反了", mode.id, field.key);
                    let default = field.default.as_i64().unwrap();
                    assert!(
                        (min..=max).contains(&default),
                        "{}.{} 的默认值落在 min/max 之外",
                        mode.id,
                        field.key
                    );
                } else {
                    assert!(
                        field.min.is_none() && field.max.is_none(),
                        "{}.{} 非数字却带了范围",
                        mode.id,
                        field.key
                    );
                }
            }
        }
    }

    #[test]
    fn list_modes_shape_is_camel_case_and_complete() {
        let listed = list_modes_json();
        let arr = listed.as_array().unwrap();
        assert_eq!(arr.len(), registry().len());

        let normal = &arr[0];
        assert_eq!(normal["id"], MODE_NORMAL);
        assert_eq!(normal["label"], "自动对话");
        assert!(!normal["description"].as_str().unwrap().is_empty());

        // 每一项都得带 withRetry：定死玩法的那些档靠它决定顶上那个开关摆哪一个。
        // 缺了的话前端读到 undefined，会一路退化成「普通」——而那一档可能本该是重试。
        for mode in arr {
            let id = mode["id"].as_str().unwrap();
            assert_eq!(
                mode["withRetry"],
                json!(find(id).unwrap().entry.with_retry()),
                "{id} 的 withRetry 与注册表对不上"
            );
        }

        let first = &normal["fields"][0];
        assert_eq!(first["key"], "launchDelayMs");
        assert_eq!(first["kind"], "number");
        assert_eq!(first["default"], 800);
        assert_eq!(first["min"], 0);
        assert_eq!(first["max"], 10_000);
        assert!(first["placeholder"].is_null());

        // 每一项都齐这七个键，前端不用对不同模式写分支。
        for mode in arr {
            for field in mode["fields"].as_array().unwrap() {
                for key in [
                    "key",
                    "label",
                    "kind",
                    "default",
                    "min",
                    "max",
                    "placeholder",
                    "persistence",
                ] {
                    assert!(field.get(key).is_some(), "字段缺 {key}: {field}");
                }
            }
        }
    }

    #[test]
    fn normalize_fills_defaults_clamps_and_drops_unknown_keys() {
        // 什么都不传 = 全默认，与写死的 BatchPacing::default() 逐字相同。
        let empty = normalize_config(MODE_NORMAL, None);
        assert_eq!(empty["launchDelayMs"], 800);
        assert_eq!(empty["warmupMs"], 0);
        assert_eq!(empty["burst"], false);

        let raw = json!({
            "launchDelayMs": 99_999,   // 超上限，夹到 10_000
            "burst": "yes",            // 类型不对，回落默认
            "whatever": 1,             // schema 没声明，丢弃
        });
        let normalized = normalize_config(MODE_NORMAL, Some(&raw));
        assert_eq!(normalized["launchDelayMs"], 10_000);
        assert_eq!(normalized["burst"], false);
        assert_eq!(normalized["warmupMs"], 0);
        assert!(!normalized.contains_key("whatever"));

        // 未知模式没有 schema，调用方全部回落自己的默认值。
        assert!(normalize_config("nope", Some(&raw)).is_empty());
    }

    #[test]
    fn slot_mode_reports_the_summary_shape_built_ins_stay_silent() {
        let summary = BatchSummary {
            batch_id: "batch-1".into(),
            total: 2,
            completed: 1,
            failed: 1,
            tasks: vec![TaskSummary {
                id: "t1".into(),
                title: "ZhiMoAll-1".into(),
                status: "done".into(),
                composer_id: "cmp-1".into(),
                client_id: "win-1".into(),
                submit: true,
                dispatched_at_ms: Some(0),
                mounted_at_ms: None,
            }],
        };
        let shape = summary.to_json();
        assert_eq!(shape["batchId"], "batch-1");
        assert_eq!(shape["tasks"][0]["composerId"], "cmp-1");
        assert!(shape["tasks"][0]["mountedAtMs"].is_null());
        // 批后链要靠这两个才发得出 composer 命令、才分得清「只建不发」的任务。
        assert_eq!(shape["tasks"][0]["clientId"], "win-1");
        assert_eq!(shape["tasks"][0]["submit"], true);

        // 默认钩子对内置模式是纯粹的空操作，不会 panic 也不改任何状态。
        on_batch_complete(MODE_NORMAL, &summary);
        on_batch_complete(MODE_REFUND, &summary);
    }
}
