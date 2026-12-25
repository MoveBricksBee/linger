// Load the application modules directly. Platform I/O and session metadata
// are simulated by the fixtures. The database, queue, receipt merger and parser are real.
#![allow(dead_code, unused_imports)]

mod store {
    pub type Store = crate::AppHandle;
    pub struct Session {
        pub id: String,
        pub extra: serde_json::Value,
    }
    pub fn now_ms() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    /// 进程内唯一 id：`<prefix><毫秒>-<计数>`
    pub fn gen_id(prefix: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "{prefix}{}-{}",
            now_ms(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }
}
mod autochat {
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct ModelParam {
        pub id: String,
        pub value: String,
    }
    pub mod linger_bridge {
        pub fn normalize_group_key(s: &str) -> String {
            s.to_owned()
        }
    }
}
mod cursor_identity {
    include!(concat!(env!("OUT_DIR"), "/identity.rs"));
}
mod platforms {
    pub mod chatgpt_native {
        pub fn session_binding(_: &crate::AppHandle, _: &str) -> Option<serde_json::Value> {
            Some(serde_json::json!({"id":"A"}))
        }
    }
    pub mod antigravity_desktop {
        pub fn read_account_quota() -> Result<serde_json::Value, String> {
            crate::SNAPSHOT.with(|s| s.borrow().clone())
        }
    }
    pub mod grok_bot {
        pub const GROK_BOT_SESSION_PREFIX: &str = "grok-bot-";
    }
    pub mod kiro_ide {
        pub const PREFIX: &str = "kiro-ide-";
    }
}
mod session_list {
    #[derive(serde::Deserialize)]
    pub struct WorkflowSummary {}
    impl WorkflowSummary {
        pub fn pending_review_sessions(&self) -> std::iter::Empty<&str> {
            std::iter::empty()
        }
        pub fn id(&self) -> &str {
            unreachable!()
        }
        pub fn title(&self) -> String {
            unreachable!()
        }
    }
    pub struct RemovalBlock {
        pub session_id: String,
    }
    impl RemovalBlock {
        pub fn new(_: String, _: &str, _: String, _: String) -> Self {
            unreachable!()
        }
    }
}
#[path = "../../src-tauri/src/quota"]
mod quota {
    pub fn cursor_quota_fresh() -> Result<(String, parse::ParsedQuota), String> {
        crate::SNAPSHOT.with(|s| {
            Ok((
                "A".into(),
                parse::parse_usage_summary(&s.borrow().clone()?)?,
            ))
        })
    }
    include!(concat!(env!("OUT_DIR"), "/quota_time.rs"));
    pub mod parse;
}
#[path = "../../src-tauri/src/workflows"]
mod workflows {
    pub const SCHEMA_VERSION: u32 = 1;
    pub const MAX_CONTEXT_CHARS: usize = 80_000;

    pub type Result<T> = std::result::Result<T, String>;
    pub mod adapter;
    pub mod context;
    pub mod engine;
    pub mod project_groups;
    pub mod repository;
    pub mod result;
    pub mod review_evidence;
    pub mod types;
    pub mod verification;
    pub mod workspace;
    mod executor_report {
        pub fn read(
            _: &super::workspace::Workspace,
            _: &str,
            _: &str,
        ) -> super::Result<Option<serde_json::Value>> {
            Ok(None)
        }
    }
    mod clients {
        include!("client_fixture.rs");
    }
    mod runtime {
        include!("runtime_fixture.rs");
    }
    mod cases {
        include!("cases.rs");
    }
}
include!("platform.rs");
thread_local! {
    static SNAPSHOT:RefCell<Result<Value,String>>=RefCell::new(Err("unavailable".into()));
}
