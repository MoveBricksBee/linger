use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Result<T> = std::result::Result<T, String>;

pub const MAX_INLINE_CHARS: usize = 80_000;
pub const INLINE_CHUNK_CHARS: usize = 70_000;
pub const SUMMARY_TIMEOUT_MS: i64 = 10 * 60 * 1_000;

/// 转移接续模式。兼容旧前端的 `system_jsonl` 别名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// 优先读取源客户端原生对话记录并去敏整理，读不到时自动回退到 Linger 本地消息。
    #[serde(alias = "system_jsonl")]
    NativeArchive,
    /// 直接导出 Linger 本地保存的对话消息。
    ContextFile,
    /// 先由源会话助手撰写结构化摘要，待摘要写完后再仅带摘要投递给目标会话。
    ContextFileSummarize,
}

impl HandoffMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeArchive => "native_archive",
            Self::ContextFile => "context_file",
            Self::ContextFileSummarize => "context_file_summarize",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "native_archive" | "system_jsonl" => Ok(Self::NativeArchive),
            "context_file" => Ok(Self::ContextFile),
            "context_file_summarize" => Ok(Self::ContextFileSummarize),
            other => Err(format!("不支持的转移模式：{other}")),
        }
    }
}

/// 目标选择模式：选择已有会话，或在目标客户端自动新建会话。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffTargetMode {
    #[default]
    #[serde(alias = "existing_session")]
    Existing,
    #[serde(alias = "new_session", alias = "new")]
    CreateNew,
}

impl HandoffTargetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Existing => "existing",
            Self::CreateNew => "create_new",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "" | "existing" | "existing_session" => Ok(Self::Existing),
            "create_new" | "new_session" | "new" => Ok(Self::CreateNew),
            other => Err(format!("不支持的目标模式：{other}")),
        }
    }
}

/// 自动新建目标会话时的配置规格（全部可选参数留空则沿用目标客户端默认）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetCreateSpec {
    pub engine: String,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub max_mode: bool,
    #[serde(default)]
    pub model_params: Option<Value>,
}

impl TargetCreateSpec {
    pub fn normalized(mut self) -> Self {
        let clean = |v: Option<String>| {
            v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        self.engine = self.engine.trim().to_ascii_lowercase();
        self.workspace = clean(self.workspace)
            .map(|s| super::capabilities::normalize_path_str(&s));
        self.transport = clean(self.transport).map(|s| s.to_ascii_lowercase());
        self.agent_id = clean(self.agent_id);
        self.agent_name = clean(self.agent_name);
        self.mode = clean(self.mode);
        self.model = clean(self.model);
        self.effort = clean(self.effort);
        if self
            .model_params
            .as_ref()
            .is_some_and(|v| v.is_null() || v.as_array().is_some_and(|a| a.is_empty()))
        {
            self.model_params = None;
        }
        self
    }

    pub fn is_silent_chatgpt(&self) -> bool {
        self.engine == "chatgpt" && self.transport.as_deref() == Some("silent")
    }
}

/// 转移任务状态机阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffPhase {
    Prepared,
    Exporting,
    SummaryRequested,
    SummaryNeedsConfirm,
    SummaryReady,
    CreatingTarget,
    WaitingTarget,
    Delivering,
    Delivered,
    DeliveryUnknown,
    Completed,
    Failed,
    Cancelled,
}

impl HandoffPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Exporting => "exporting",
            Self::SummaryRequested => "summary_requested",
            Self::SummaryNeedsConfirm => "summary_needs_confirm",
            Self::SummaryReady => "summary_ready",
            Self::CreatingTarget => "creating_target",
            Self::WaitingTarget => "waiting_target",
            Self::Delivering => "delivering",
            Self::Delivered => "delivered",
            Self::DeliveryUnknown => "delivery_unknown",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

/// 目标客户端的投递方式分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTransport {
    McpWait,
    NativeTurn,
    CliResume,
}

/// 提示词中的回复通道指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyChannel {
    McpWait,
    NativeOrMcp,
    Native,
}

/// 目标客户端本地文件读取能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileAccess {
    AnyLocal,
    Workspace,
    None,
}

/// 转移完成后的源会话收尾策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClosePolicy {
    CloseWait,
    CloseWaitIfPresent,
    MarkOnly,
}

/// 交接内容实际传给目标会话的形式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryFormat {
    FileRef,
    Inline,
}

/// 原生记录读取器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptReaderKind {
    CursorSqlite,
    ChatGptRollout,
    AntigravityJsonl,
    GrokUpdates,
    GrokBotCdp,
    ClaudeJsonl,
    KiroLocal,
}

/// 单个客户端会话的能力描述（后端单一来源）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    pub engine: String,
    pub label: String,
    pub group_id: String,
    pub group_label: String,
    pub delivery: DeliveryTransport,
    pub reply_channel: ReplyChannel,
    pub file_access: FileAccess,
    pub can_write_summary: bool,
    pub summary_via_file: bool,
    pub source_close: SourceClosePolicy,
    pub transcript_reader: TranscriptReaderKind,
    pub requires_workspace_rules: bool,
    pub is_silent: bool,
}

/// 目标规则文件解析结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesResolution {
    pub required: bool,
    pub status: String,
    pub path: Option<String>,
    pub workspace: Option<String>,
    pub reason: Option<String>,
    pub can_write_rules: bool,
}

/// 目标会话在弹窗中的可选状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSessionInfo {
    pub id: String,
    pub title: String,
    pub engine: String,
    pub engine_label: String,
    pub group_id: String,
    pub group_label: String,
    pub workspace: Option<String>,
    pub status_kind: String,
    pub status_text: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub can_write_rules: bool,
    pub fixable_rules_workspace: Option<String>,
    pub delivery_format: DeliveryFormat,
    pub delivery_note: String,
    pub rules_path: Option<String>,
    pub queued_until_wait: bool,
    pub capabilities: ClientCapabilities,
}

/// 按客户端分组的目标列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetClientGroup {
    pub id: String,
    pub label: String,
    pub engines: Vec<String>,
    pub sessions: Vec<TargetSessionInfo>,
}

/// 模式在当前源会话上的可用性。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeAvailability {
    pub mode: HandoffMode,
    pub title: String,
    pub description: String,
    pub available: bool,
    pub reason: Option<String>,
    pub recommended: bool,
}

/// 可供「自动新建目标会话」选择的工作区目录候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceChoice {
    pub path: String,
    pub name: String,
    pub source: String,
    pub has_cursor_window: bool,
}

/// Grok Bot 自动新建/绑定目标时可选的 Agent 项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTargetAgentOption {
    pub agent_id: String,
    pub name: String,
    pub has_existing_session: bool,
    pub existing_session_id: Option<String>,
}

/// 目标客户端的可选形态/通道（例如 ChatGPT 桌面/静默、Kiro CLI/IDE）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTargetVariantOption {
    pub id: String,
    pub label: String,
    pub engine: String,
    pub transport: Option<String>,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub is_default: bool,
}

/// 弹窗「自动新建会话」页签中的单个目标客户端评估项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTargetClientOption {
    pub id: String,
    pub label: String,
    pub default_engine: String,
    pub default_transport: Option<String>,
    pub available: bool,
    #[serde(default)]
    pub account_blocked: bool,
    pub unavailable_reason: Option<String>,
    pub requires_workspace: bool,
    pub auto_writes_rules: bool,
    pub supports_model_options: bool,
    pub delivery_format: DeliveryFormat,
    pub delivery_note: String,
    pub rules_path: Option<String>,
    pub variants: Vec<NewTargetVariantOption>,
    pub agents: Vec<NewTargetAgentOption>,
    pub capabilities: ClientCapabilities,
}

/// `preview` 接口返回的完整前端渲染模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffPreview {
    pub source_id: String,
    pub source_title: String,
    pub source_engine: String,
    pub source_engine_label: String,
    pub source_workspace: Option<String>,
    pub source_available: bool,
    pub source_unavailable_reason: Option<String>,
    pub source_capabilities: ClientCapabilities,
    pub export_dir: Option<String>,
    pub export_dir_is_fallback: bool,
    pub modes: Vec<ModeAvailability>,
    pub groups: Vec<TargetClientGroup>,
    pub selected_target_id: Option<String>,
    pub target_mode: HandoffTargetMode,
    pub selected_create_spec: Option<TargetCreateSpec>,
    pub selected_create_available: bool,
    pub selected_create_reason: Option<String>,
    pub new_clients: Vec<NewTargetClientOption>,
    pub workspace_choices: Vec<WorkspaceChoice>,
    pub default_workspace: Option<String>,
    pub selected_mode: HandoffMode,
    pub delivery_format: Option<DeliveryFormat>,
    pub delivery_badge: Option<String>,
    pub inline_char_count: Option<usize>,
    pub inline_chunk_count: usize,
    pub inline_recommend_summary: bool,
    pub rules_path: Option<String>,
    pub preview_prompt: String,
    pub summary_prompt_preview: Option<String>,
}

/// 持久化在 `session_handoff.db` 中的一条转移记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffRecord {
    pub id: String,
    pub operation_id: String,
    pub revision: u64,
    pub source_id: String,
    pub source_title: String,
    pub source_engine: String,
    pub source_workspace: Option<String>,
    pub target_id: String,
    pub target_title: String,
    pub target_engine: String,
    pub target_workspace: Option<String>,
    #[serde(default)]
    pub target_mode: HandoffTargetMode,
    #[serde(default)]
    pub target_create: Option<TargetCreateSpec>,
    #[serde(default)]
    pub target_created: bool,
    #[serde(default)]
    pub target_create_failed: bool,
    pub mode: HandoffMode,
    pub phase: HandoffPhase,
    pub delivery_format: DeliveryFormat,
    pub delivery_id: String,
    /// Only an explicit retry after checking the destination may replace a
    /// receipt with an uncertain outcome. Busy retries keep the same ID.
    #[serde(default)]
    pub chunk_retry: u32,
    /// First revision of this uninterrupted wait, reset on actual progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since_revision: Option<u64>,
    pub summary_delivery_id: Option<String>,
    pub export_dir: Option<String>,
    pub archive_path: Option<String>,
    pub archive_sha256: Option<String>,
    pub summary_path: Option<String>,
    pub summary_placeholder_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_summary: Option<String>,
    pub summary_via_file: bool,
    pub transcript_source: Option<String>,
    pub transcript_segment_count: usize,
    pub rules_path: Option<String>,
    pub chunks: Vec<String>,
    pub chunk_index: usize,
    pub source_baseline_messages: usize,
    #[serde(default)]
    pub summary_min_signal: u64,
    pub summary_requested_at: Option<i64>,
    pub source_closed: bool,
    pub error: Option<String>,
    pub status_message: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
}

impl HandoffRecord {
    pub fn current_delivery_id(&self) -> String {
        let id = if self.chunks.len() <= 1 || self.chunk_index == 0 {
            self.delivery_id.clone()
        } else {
            format!("{}:part:{}", self.delivery_id, self.chunk_index + 1)
        };
        if self.chunk_retry > 0 {
            format!("{id}:retry:{}", self.chunk_retry)
        } else {
            id
        }
    }

    pub fn advance_chunk(&mut self) {
        self.chunk_index += 1;
        self.chunk_retry = 0;
        self.waiting_since_revision = None;
        self.phase = HandoffPhase::WaitingTarget;
        self.error = None;
    }

    pub fn is_queued(&self) -> bool {
        self.phase == HandoffPhase::WaitingTarget
            || (self.phase == HandoffPhase::SummaryRequested
                && self.error.as_deref().is_some_and(|e| e.starts_with("pending_summary_send:")))
    }

    pub fn current_chunk(&self) -> Option<&str> {
        self.chunks.get(self.chunk_index).map(String::as_str)
    }
}

/// 审计日志事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffEvent {
    pub id: i64,
    pub handoff_id: String,
    pub kind: String,
    pub detail: String,
    pub created_at: i64,
}

/// 从旧版桌面 localStorage outbox 迁移过来的 `restore` 项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyRestoreItem {
    pub key: Option<String>,
    pub source_id: String,
    pub target_id: String,
    pub system_prompt_for_target: String,
    #[serde(default)]
    pub requires_source_wait: bool,
    #[serde(default)]
    pub delete_source_after_handoff: bool,
    #[serde(default)]
    pub skip_source_linger_close: bool,
    #[serde(default)]
    pub allow_empty_source_messages: bool,
}

/// 核对投递结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileOutcome {
    pub handoff: HandoffRecord,
    pub status: String,
    pub detail: String,
    pub raw_receipt: Option<Value>,
}
