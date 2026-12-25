//! These capabilities describe existing transports, not production certification.
use serde::{Deserialize, Serialize};

use super::types::{Role, StepAttempt};

pub const ENGINES: &[&str] = &["chatgpt", "claude", "grok", "antigravity", "kiro", "kiro-ide", "cursor", "grok-bot"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAccess {
    Snapshot,
    Evidence,
}

pub fn uses_review_snapshot(engine: &str) -> bool {
    matches!(engine, "claude" | "grok")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub engine: &'static str,
    pub label: &'static str,
    pub transport: &'static str,
    pub workspace_execution: bool,
    pub supported_roles: &'static [Role],
    pub review_access: ReviewAccess,
    pub execution_transport: Option<&'static str>,
    pub session_modes: bool,
    pub session_models: bool,
    pub requires_existing_session: bool,
    pub cancel: bool,
    pub workflow_ready: bool,
    pub live_validated: bool,
}

pub fn capabilities(engine: &str) -> Option<Capabilities> {
    let (engine, label, transport, execution_transport, session_modes) = match engine {
        "chatgpt" => ("chatgpt", "ChatGPT", "desktop", Some("silent"), false),
        "grok" => ("grok", "Grok CLI", "acp", None, true),
        "claude" => ("claude", "Claude Code", "acp", None, true),
        "antigravity" => ("antigravity", "Antigravity", "desktop", None, false),
        "kiro" => ("kiro", "Kiro CLI", "acp", None, false),
        "kiro-ide" => ("kiro-ide", "Kiro IDE", "acp", None, false),
        "cursor" => ("cursor", "Cursor", "desktop", None, false),
        "grok-bot" => ("grok-bot", "Grok Bot", "bot-agent", None, false),
        _ => return None,
    };
    Some(Capabilities {
        engine, label, execution_transport, session_modes,
        supported_roles: &[Role::Plan, Role::Execute, Role::Review, Role::Text],
        review_access: if uses_review_snapshot(engine) { ReviewAccess::Snapshot } else { ReviewAccess::Evidence },
        session_models: !matches!(engine, "grok-bot" | "kiro-ide"),
        requires_existing_session: engine == "grok-bot",
        transport,
        workspace_execution: true,
        cancel: true,
        workflow_ready: true,
        live_validated: false,
    })
}

pub fn owns_session(engine: &str, id: &str) -> bool {
    if engine == "kiro" && id.starts_with(crate::platforms::kiro_ide::PREFIX) {
        return false;
    }
    if engine == "cursor" {
        return crate::cursor_identity::looks_like_composer_id(id);
    }
    if engine == "grok-bot" {
        return id.strip_prefix(crate::platforms::grok_bot::GROK_BOT_SESSION_PREFIX)
            .is_some_and(|suffix| !suffix.trim().is_empty());
    }
    id.strip_prefix(&format!("{engine}-"))
        .is_some_and(|suffix| !suffix.is_empty())
        && capabilities(engine).is_some()
}

/// A native ID and an explicitly stored platform must agree. Old Cursor rows
/// commonly have a bare composer UUID and no platform metadata.
pub fn session_engine(session: &crate::store::Session) -> Option<&'static str> {
    let platform = session.extra.get("platform").and_then(serde_json::Value::as_str);
    ENGINES.iter().copied().find(|engine| owns_session(engine, &session.id)
        && platform.filter(|p| !p.is_empty()).is_none_or(|p| p == *engine))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryFailure {
    QuotaExhausted {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reset_at_ms: Option<i64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryReceipt {
    Busy,
    Accepted { turn_id: String },
    Rejected { reason: String },
    QuotaRejected { reason: String, reset_at_ms: Option<i64> },
    Unknown { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    WaitSettled,
    AcpTurnSettled,
    DesktopTurnSettled,
    NativeTurnSettled,
    Progress,
    KeepAlive,
    Superseded,
    TransportFailed,
    Disconnected,
    UserIntervention,
    PermissionRequired,
}
impl EvidenceKind {
    pub fn completion_candidate(self) -> bool {
        matches!(
            self,
            Self::WaitSettled | Self::AcpTurnSettled | Self::DesktopTurnSettled | Self::NativeTurnSettled
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientEvent {
    pub dispatch_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub kind: EvidenceKind,
    pub body: String,
    pub code_snapshot_id: Option<String>,
    #[serde(default)]
    pub code_diff: Option<String>,
    #[serde(default)]
    pub verification: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_page_interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<DeliveryFailure>,
}

impl ClientEvent {
    pub fn page_interrupted(&self) -> bool {
        self.kind == EvidenceKind::TransportFailed && self.review_page_interrupted
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryObservation {
    /// The adapter has positively established that no send occurred.
    NotSent,
    /// Exact legacy Review config rejection with a pristine original draft.
    /// The original dispatch can be requeued once without human attestation.
    LegacyReviewConfigNotSent { dispatch_id: String },
    Accepted {
        turn_id: String,
    },
    /// The bound native owner ended an already accepted Review unsuccessfully.
    ReviewEnded { dispatch_id: String, outcome: &'static str },
    Unknown,
}

/// Implementations MUST NOT retry sends internally after an uncertain outcome.
/// Errors must be classified as Unknown unless non-delivery is established.
/// No database/state lock may be held while invoking these methods.
pub trait WorkflowAdapter {
    fn send(&self, attempt: &StepAttempt) -> DeliveryReceipt;
    fn reconcile(&self, attempt: &StepAttempt) -> DeliveryObservation;
    /// true means the target turn has acknowledged cancellation, not merely
    /// that a stop button was clicked or a request was queued.
    fn cancel(&self, attempt: &StepAttempt) -> bool;
}
