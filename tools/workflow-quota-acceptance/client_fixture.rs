use super::{adapter::*, repository::Repository, runtime, types::*};
use crate::{
    client_accounts::{managed::Profile, Client},
    AppHandle as Store,
};
use serde_json::{json, Value};
use std::{cell::Cell, sync::Arc};

mod claude {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/claude.rs"));
}
struct Spec {
    engine: &'static str,
}
struct Acp {
    spec: Spec,
}
const KIRO_PLATFORM: &str = "kiro";
const CLAUDE_PLATFORM: &str = "claude";
fn notify(rpc: Value, update: Value, wf_failed: bool) -> Option<DeliveryFailure> {
    let rt = Acp {
        spec: Spec {
            engine: CLAUDE_PLATFORM,
        },
    };
    let quota_rejected = false;
    let claude_quota = claude::exhausted_error(&rpc);
    let claude_update_quota = claude::rate_limit_from_update(&update);
    include!(concat!(env!("OUT_DIR"), "/notification.rs"))
}
fn update() -> Value {
    json!({"update":{"sessionUpdate":"usage_update","_meta":{"_claude/rateLimit":{"status":"rejected","rateLimitType":"weekly","resetsAt":2000000000}}}})
}
#[test]
fn combined_signals() {
    assert_eq!(
        notify(json!({"message":"429 quota"}), Value::Null, true),
        None
    );
    assert!(notify(json!({"code":429}), Value::Null, true).is_some());
    let result = notify(json!({"code":429}), update(), true);
    assert!(
        matches!(
            result,
            Some(DeliveryFailure::QuotaExhausted {
                reset_at_ms: Some(2000000000000),
                ..
            })
        ),
        "{result:?}"
    );
}
#[test]
fn update_alone() {
    assert_eq!(notify(Value::Null, Value::Null, false), None);
    let result = notify(Value::Null, update(), false);
    assert!(matches!(
        result,
        Some(DeliveryFailure::QuotaExhausted {
            reset_at_ms: Some(2000000000000),
            ..
        })
    ));
}

#[derive(Default, Debug)]
struct VisibleTurn {
    matched: bool,
    failed: bool,
    body: Option<String>,
    failure: Option<DeliveryFailure>,
}
struct Native {
    user: String,
    user_key: String,
    answer: Option<String>,
}
fn cursor_wait_origin(origin: &Option<String>, _: &StepAttempt) -> Option<String> {
    origin.clone()
}
include!(concat!(env!("OUT_DIR"), "/cursor.rs"));
#[test]
fn cursor_mcp() {
    let repo = Repository::memory();
    let run = super::cases::cursor_run(&repo);
    let a = run.active_attempt().unwrap();
    let check = |key: &str, origin: Option<&str>, code: &str| {
        let native = Native {
            user: if origin.is_some() {
                "earlier user".into()
            } else {
                a.prompt.clone()
            },
            user_key: key.into(),
            answer: None,
        };
        observe(
            &run,
            a,
            native,
            json!({"status":"failed","errorCode":code}),
            origin.map(str::to_owned),
        )
        .unwrap()
        .1
    };
    let code = "ERROR_OUT_OF_USAGE";
    assert!(check("normal", None, code).failure.is_some());
    assert!(check("different", Some("original"), code).failure.is_none());
    assert!(
        check("original", Some("original"), "ERROR_USER_ABORTED_REQUEST")
            .failure
            .is_none()
    );
    let matched = check("original", Some("original"), code);
    assert!(
        matched.matched && matched.failed && matched.failure.is_some(),
        "{matched:?}"
    );
}

thread_local! {
    pub(super) static CREATING:Cell<bool>=Cell::new(false);
    static SWITCHES:Cell<usize>=Cell::new(0);
}
fn active_profile(_: &Store, _: Client) -> Result<Option<Profile>, String> {
    Ok(Some(Profile {
        id: "A".into(),
        identity: crate::client_accounts::managed::Identity { label: "A".into() },
    }))
}
fn route_quota(
    _: &Store,
    _: Client,
    _: &str,
    _: &str,
    _: Option<&str>,
) -> Result<Option<Profile>, String> {
    Err("No account currently available".into())
}
include!(concat!(env!("OUT_DIR"), "/creation.rs"));
#[test]
fn initial_binding() {
    let store = Store::new();
    for client in [Client::Grok, Client::Kiro] {
        CREATING.with(|v| v.set(false));
        assert!(profile_for_creation(&store, client, "workspace", "model").is_err());
        CREATING.with(|v| v.set(true));
        let account = profile_for_creation(&store, client, "workspace", "model");
        CREATING.with(|v| v.set(false));
        assert_eq!(account.unwrap().unwrap().id, "A");
    }
}
struct Grok {
    account: Option<Profile>,
    store: Store,
}
impl Store {
    fn session_workspace(&self, _: &str) -> Option<String> {
        Some("workspace".into())
    }
}
fn model_choice_for_send(_: &Store, _: &Grok, _: &str) -> Option<(String, ())> {
    Some(("model".into(), ()))
}
impl Grok {
    fn verify_account(&self) -> Result<(), String> {
        Ok(())
    }
    fn rpc_wait(
        &self,
        _: &str,
        _: Value,
        _: Option<()>,
        _: Option<&str>,
        flag: Option<&mut bool>,
    ) -> Result<Value, String> {
        *flag.unwrap() = true;
        Err("quota rejection".into())
    }
    fn with_store(&self, callback: impl FnOnce(&Store)) {
        callback(&self.store)
    }
}
mod managed {
    use super::*;
    pub fn after_quota_rejection(
        _: &Store,
        _: Client,
        _: &Profile,
        _: &str,
        _: &str,
    ) -> Result<(), String> {
        SWITCHES.with(|s| s.set(s.get() + 1));
        Ok(())
    }
}
include!(concat!(env!("OUT_DIR"), "/grok.rs"));
#[test]
fn global_default() {
    let store = Store::new();
    let grok = Arc::new(Grok {
        account: active_profile(&store, Client::Grok).unwrap(),
        store,
    });
    SWITCHES.with(|v| v.set(0));
    for dispatch in [None, Some("workflow-d".into())] {
        runtime::CURRENT.with(|v| v.replace(dispatch));
        let mut rejected = false;
        assert!(grok
            .wait_prompt_observing("a", vec![], "grok-a", &mut rejected)
            .is_err());
        assert!(rejected);
        SWITCHES.with(|v| {
            assert_eq!(
                v.get(),
                1,
                "only the ordinary conversation should select a new global default"
            )
        });
    }
}
