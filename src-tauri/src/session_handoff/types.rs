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

/// 转移任务状态机阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffPhase {
    Prepared,
    Exporting,
    SummaryRequested,
    SummaryNeedsConfirm,
    SummaryReady,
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
    pub mode: HandoffMode,
    pub phase: HandoffPhase,
    pub delivery_format: DeliveryFormat,
    pub delivery_id: String,
    pub summary_delivery_id: Option<String>,
    pub export_dir: Option<String>,
    pub archive_path: Option<String>,
    pub archive_sha256: Option<String>,
    pub summary_path: Option<String>,
    pub summary_placeholder_sha256: Option<String>,
    pub summary_via_file: bool,
    pub transcript_source: Option<String>,
    pub transcript_segment_count: usize,
    pub rules_path: Option<String>,
    pub chunks: Vec<String>,
    pub chunk_index: usize,
    pub source_baseline_messages: usize,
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
        if self.chunks.len() <= 1 || self.chunk_index == 0 {
            self.delivery_id.clone()
        } else {
            format!("{}:part:{}", self.delivery_id, self.chunk_index + 1)
        }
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
