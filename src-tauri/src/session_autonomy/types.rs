use serde::{Deserialize, Serialize};
use std::path::Path;
pub type Result<T> = std::result::Result<T, String>;
pub const MAX_REQUIREMENT_BYTES: usize = 20_000;

pub fn validate_requirement(text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err("autonomy_invalid_requirement".into());
    }
    if text.len() > MAX_REQUIREMENT_BYTES {
        return Err(format!("autonomy_requirement_too_long:{}", text.len() - MAX_REQUIREMENT_BYTES));
    }
    Ok(())
}
pub(crate) fn valid(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err("autonomy_invalid_id".into());
    }
    Ok(())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    AutoReply,
    Unattended,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Paused,
    Attaching,
    Ready,
    Running,
    WaitingQuota,
    WaitingResource,
    NeedsInput,
    Reconciling,
    Quiescing,
    Verifying,
    Repair,
    AwaitingAcceptance,
    Completed,
    Cancelled,
    BudgetExhausted,
}
impl Phase {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
    pub fn permits(self, next: Self) -> bool {
        use Phase::*;
        if self.terminal() {
            return self == next;
        }
        if matches!(next, Paused | Cancelled | Reconciling | BudgetExhausted) {
            return true;
        }
        match self {
            Paused => matches!(next, Attaching),
            Attaching => matches!(
                next,
                Ready | Running | NeedsInput | WaitingQuota | WaitingResource
            ),
            Ready | Repair => matches!(
                next,
                Attaching | Running | Quiescing | WaitingQuota | WaitingResource | NeedsInput
            ),
            Running => matches!(next, Ready | Quiescing | NeedsInput | WaitingQuota),
            WaitingQuota | WaitingResource => {
                matches!(next, Ready | Running | Attaching | NeedsInput)
            }
            NeedsInput => matches!(next, Attaching),
            Reconciling => matches!(next, Attaching | Ready | Running | Quiescing | NeedsInput),
            Quiescing => matches!(next, Verifying | NeedsInput | Attaching),
            Verifying => matches!(next, Completed | Repair | NeedsInput | AwaitingAcceptance),
            AwaitingAcceptance => matches!(next, Completed | Repair | NeedsInput),
            BudgetExhausted => false,
            Completed | Cancelled => false,
        }
    }
}
pub const CURSOR_GOAL_ACCOUNT: &str = "cursor-local";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalOwner<'a> {
    pub account_id: &'a str,
    pub user_id: Option<&'a str>,
}

impl GoalOwner<'static> {
    pub const CURSOR: Self = Self { account_id: CURSOR_GOAL_ACCOUNT, user_id: None };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub thread_id: String,
    pub requirement: String,
    pub requirement_revision: u64,
    pub control_revision: u64,
    pub generation: u64,
    pub mode: Mode,
    pub phase: Phase,
    pub rounds_used: u32,
    pub rounds_reserved: u32,
    pub max_rounds: u32,
    pub active_ms: u64,
    pub max_active_ms: u64,
}
impl Goal {
    pub fn new(id: &str, account: &str, thread: &str, requirement: &str) -> Result<Self> {
        for value in [id, account, thread] {
            valid(value)?;
        }
        validate_requirement(requirement)?;
        Ok(Self {
            id: id.into(),
            account_id: account.into(),
            user_id: None,
            thread_id: thread.into(),
            requirement: requirement.into(),
            requirement_revision: 1,
            control_revision: 0,
            generation: 0,
            mode: Mode::Off,
            phase: Phase::Paused,
            rounds_used: 0,
            rounds_reserved: 0,
            max_rounds: 100,
            active_ms: 0,
            max_active_ms: 86_400_000,
        })
    }
    pub fn owner(&self) -> GoalOwner<'_> {
        GoalOwner { account_id: &self.account_id, user_id: self.user_id.as_deref() }
    }
    pub fn needs_legacy_handoff(&self) -> bool {
        self.user_id.is_none() && self.owner() != GoalOwner::CURSOR && !self.phase.terminal()
    }
    pub(crate) fn validate_initial(&self) -> Result<()> {
        let mut initial = Self::new(&self.id, &self.account_id, &self.thread_id, &self.requirement)?;
        if let Some(user) = &self.user_id {
            valid(user)?;
        }
        initial.user_id.clone_from(&self.user_id);
        if initial != *self {
            return Err("autonomy_invalid_initial_goal".into());
        }
        Ok(())
    }
    pub fn local_thread(session_id: &str) -> String {
        format!("local:{session_id}")
    }
    pub fn awaits_native_thread(&self, session_id: &str) -> bool {
        self.thread_id.strip_prefix("local:") == Some(session_id)
    }
    pub fn has_budget(&self) -> bool {
        self.rounds_used
            .checked_add(self.rounds_reserved)
            .is_some_and(|n| n < self.max_rounds)
            && self.active_ms < self.max_active_ms
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resource {
    Directory(String),
    Named(String),
    Fence { domain: String, shared: bool },
}
impl Resource {
    pub fn directory(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .map_err(|_| "autonomy_resource_missing")?;
        if !path.is_dir() {
            return Err("autonomy_resource_not_directory".into());
        }
        let key = path.to_string_lossy().replace('\\', "/");
        #[cfg(windows)]
        let key = key.to_lowercase();
        Ok(Self::Directory(key.trim_end_matches('/').to_owned()))
    }
    pub fn named(key: &str) -> Result<Self> {
        valid(key)?;
        Ok(Self::Named(key.into()))
    }
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        fn contains(a: &str, b: &str) -> bool {
            a == b || b.strip_prefix(a).is_some_and(|tail| tail.starts_with('/'))
        }
        match (self, other) {
            (Self::Directory(a), Self::Directory(b)) => contains(a, b) || contains(b, a),
            (Self::Named(a), Self::Named(b)) => a == b,
            (
                Self::Fence {
                    domain: a,
                    shared: sa,
                },
                Self::Fence {
                    domain: b,
                    shared: sb,
                },
            ) => a == b && !(*sa && *sb),
            _ => false,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Prepared,
    Sending,
    Unknown,
    Accepted,
    NotSent,
    Finished,
    Cancelled,
}
impl DeliveryState {
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Sending => "sending",
            Self::Unknown => "unknown",
            Self::Accepted => "accepted",
            Self::NotSent => "not_sent",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileNoticeTarget {
    pub binding_key: String,
    pub recipient_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub delivery_id: String,
    pub goal_id: String,
    pub generation: u64,
    pub requirement_revision: u64,
    pub resource_token: String,
    pub payload: String,
    pub payload_hash: String,
    #[serde(default = "default_work_round")]
    pub work_round: bool,
    pub state: DeliveryState,
}

fn default_work_round() -> bool {
    true
}
