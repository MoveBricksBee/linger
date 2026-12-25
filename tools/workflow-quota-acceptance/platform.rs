// No credentials or network. The store records observable effects of probe calls.
use crate::workflows::repository::Repository;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
pub struct AppHandle {
    pub repo: Repository,
    pub current: RefCell<String>,
    pub race: Cell<Option<fn(&Repository, &str)>>,
    pub invalid_binding: Cell<bool>,
    pub created: Cell<usize>,
    pub second: Cell<bool>,
}
impl AppHandle {
    pub fn new() -> Self {
        Self {
            repo: Repository::memory(),
            current: RefCell::default(),
            race: Cell::new(None),
            invalid_binding: Cell::new(false),
            created: Cell::new(0),
            second: Cell::new(false),
        }
    }
    pub fn state<T: 'static>(&self) -> &T {
        use std::any::Any;
        (self as &dyn Any)
            .downcast_ref()
            .or_else(|| (&self.repo as &dyn Any).downcast_ref())
            .unwrap()
    }
}
pub mod session_autonomy {
    pub fn retry_delay_ms(_: u32, _: Option<u64>, _: u64) -> u64 {
        5000
    }
}
pub mod session_handoff {
    pub fn on_native_turn_settled(_: &str, _: Option<&str>) {}
}
pub mod client_accounts {
    use super::*;
    #[derive(Copy, Clone)]
    pub enum Client {
        Grok,
        Kiro,
        Antigravity,
    }
    pub enum WorkflowChatGptQuota {
        Recovered,
        SwitchTo {
            label: String,
            binding: Value,
            exhausted_id: String,
        },
        AllExhausted {
            reset_at_ms: Option<i64>,
            exhausted_id: Option<String>,
        },
        Unavailable {
            reason: String,
        },
        AccountMismatch {
            reason: String,
        },
    }
    pub fn probe_workflow_chatgpt(
        store: &AppHandle,
        _: Option<&Value>,
        _: &str,
        exclude: &[String],
        _: std::time::Instant,
    ) -> WorkflowChatGptQuota {
        if let Some(hook) = store.race.take() {
            hook(&store.repo, &store.current.borrow());
        }
        if store.second.get() {
            if exclude.iter().any(|id| id == "A") {
                return WorkflowChatGptQuota::AllExhausted {
                    reset_at_ms: Some(crate::store::now_ms() + 60000),
                    exhausted_id: Some("B".into()),
                };
            }
            return WorkflowChatGptQuota::SwitchTo {
                label: "A".into(),
                binding: json!({"id":"A"}),
                exhausted_id: "B".into(),
            };
        }
        WorkflowChatGptQuota::SwitchTo {
            label: "B".into(),
            binding: json!({"id":"B"}),
            exhausted_id: "A".into(),
        }
    }
    pub mod managed {
        use super::*;
        pub struct Identity {
            pub label: String,
        }
        pub struct Profile {
            pub id: String,
            pub identity: Identity,
        }
        pub enum WorkflowQuotaCheck {
            Recovered,
            SwitchTo {
                profile: Profile,
                exhausted_id: String,
            },
            AllExhausted {
                reset_at_ms: Option<i64>,
                exhausted_id: Option<String>,
            },
            Unavailable {
                reason: String,
            },
            NoManagedAccounts,
            AccountMissing,
        }
        pub fn session_profile(
            store: &AppHandle,
            _: Client,
            _: &str,
        ) -> Result<Option<Profile>, String> {
            if store.invalid_binding.get() {
                Err("broken_binding".into())
            } else {
                Ok(None)
            }
        }
        pub fn probe_workflow_quota(
            store: &AppHandle,
            _: Client,
            _: Option<&str>,
            _: &str,
            _: &str,
            _: &[String],
            _: std::time::Instant,
        ) -> WorkflowQuotaCheck {
            if store.invalid_binding.get() {
                WorkflowQuotaCheck::Recovered
            } else {
                WorkflowQuotaCheck::NoManagedAccounts
            }
        }
    }
}
