//! Grok / Grok Bot / ChatGPT 桌面 / Claude CLI / Kiro CLI / Antigravity 桌面旁路入口。Cursor 路径不进这里。
//!
//! - CLI ACP：`grok-<acpUuid>`（见 `grok.rs`）
//! - 桌面 Bot：`grokbot-…`（见 `grok_bot.rs`；控制通道 = CDP UI 自动化 cdp-ui）
//! - ChatGPT 桌面：`chatgpt-…`（见 `chatgpt_desktop.rs`，调试端口 9334）
//! - Claude Code CLI：`claude-…`（见 `acp_cli.rs`）
//! - Kiro CLI：`kiro-…`（同一个 ACP 运行时，见 `acp_cli.rs` 的 `KIRO_SPEC`）
//! - Antigravity 桌面：`antigravity-…`（见 `antigravity_desktop.rs`）
//!
//! 裸 UUID 仍是 Cursor composer。`grokbot-` **不会**被 `is_grok_id` 吃掉
//!（前缀是 `grok-` 带连字符，与 `grokbot` 不同）。`chatgpt-` / `claude-` / `kiro-` / `antigravity-` 同样不是。

pub mod acp_cli;
pub mod kiro_ide;
pub mod decisions;
mod native_interactions;
mod native_surfaces;
pub(crate) mod decision_registry;
pub mod desktop_decisions;
pub mod antigravity_desktop;
pub(crate) mod antigravity_delivery;
pub(crate) mod antigravity_transcript;
pub mod chatgpt_desktop;
pub(crate) mod chatgpt_auth;
pub(crate) mod chatgpt_errors;
pub(crate) mod chatgpt_delivery;
pub mod chatgpt_native;
mod chatgpt_models;
pub mod chatgpt_decisions;
pub mod chatgpt_ingress;
pub(crate) mod chatgpt_lifecycle;
pub(crate) mod chatgpt_identity;
pub mod chatgpt_mirror;
pub mod chatgpt_recovery;
pub(crate) mod chatgpt_resume;
mod chatgpt_wait_call;
pub(crate) mod chatgpt_wait_turn;
pub mod chatgpt_workspaces;
pub mod grok;
pub mod grok_bot;
mod grok_bot_cdp;
pub mod grok_file;
pub mod grok_map;
pub mod grok_process;
pub mod grok_terminal;
pub mod kiro_cli_data;

pub use acp_cli::{is_claude_id, is_kiro_id, KIRO_PLATFORM};
pub use antigravity_desktop::{is_antigravity_id, ANTIGRAVITY_PLATFORM};
pub use chatgpt_desktop::{is_chatgpt_id, CHATGPT_PLATFORM};

pub const GROK_SESSION_PREFIX: &str = "grok-";
pub const GROK_NOT_WIRED: &str = "Grok 未接线";

pub use grok_bot::{is_grok_bot_id, GROK_BOT_CURSOR_ROUTE_ERROR, GROK_BOT_PLATFORM};

pub fn is_grok_id(id: &str) -> bool {
    id.starts_with(GROK_SESSION_PREFIX)
}

pub fn reject_unwired_grok(session_id: &str) -> Result<(), String> {
    if is_grok_bot_id(session_id) {
        return Err(GROK_BOT_CURSOR_ROUTE_ERROR.into());
    }
    if is_grok_id(session_id) {
        Err(GROK_NOT_WIRED.into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_identity::looks_like_composer_id;

    #[test]
    fn grok_prefix_is_told_apart_from_cursor_ids() {
        assert!(is_grok_id("grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_id("mcp-1-1"));
        assert!(!is_grok_id(""));
        assert!(!is_grok_id("grok"));
        assert!(is_grok_id("grok-"));
        assert!(!is_grok_id("grokbot-abc"));
        assert!(is_grok_bot_id("grokbot-abc"));
        assert!(!is_grok_id("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_id("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_id("antigravity-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(is_chatgpt_id("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(is_claude_id("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(is_antigravity_id("antigravity-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_chatgpt_id("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_claude_id("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_antigravity_id("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_antigravity_id("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!looks_like_composer_id(
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        ));
        assert!(!looks_like_composer_id(
            "chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        ));
        assert!(!looks_like_composer_id(
            "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        ));
        assert!(!looks_like_composer_id(
            "antigravity-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        ));
        assert!(looks_like_composer_id(
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        ));
        assert_eq!(
            reject_unwired_grok("grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap_err(),
            GROK_NOT_WIRED
        );
        assert_eq!(
            reject_unwired_grok("grokbot-abc").unwrap_err(),
            GROK_BOT_CURSOR_ROUTE_ERROR
        );
        assert!(reject_unwired_grok("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").is_ok());
    }

    #[test]
    fn kiro_prefix_is_its_own_engine() {
        let id = "kiro-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert!(is_kiro_id(id));
        assert!(!is_grok_id(id));
        assert!(!is_grok_bot_id(id));
        assert!(!is_claude_id(id));
        assert!(!is_chatgpt_id(id));
        assert!(!is_antigravity_id(id));
        assert!(!looks_like_composer_id(id));
        assert!(!is_kiro_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_kiro_id("mcp-1-1"));
        assert!(!is_kiro_id("kiro"));
        assert!(!is_kiro_id("claude-aaaaaaaa"));
        assert!(reject_unwired_grok(id).is_ok());
        assert_eq!(
            acp_cli::spec_for_id(id).map(|spec| spec.engine),
            Some(KIRO_PLATFORM)
        );
    }

    #[test]
    fn antigravity_prefix_is_its_own_engine() {
        let id = "antigravity-dac96034-a4e4-4c44-a569-81f752b8de8c";
        assert!(is_antigravity_id(id));
        assert!(!is_grok_id(id));
        assert!(!is_grok_bot_id(id));
        assert!(!is_claude_id(id));
        assert!(!is_kiro_id(id));
        assert!(!is_chatgpt_id(id));
        assert!(!looks_like_composer_id(id));
        assert!(!is_antigravity_id("dac96034-a4e4-4c44-a569-81f752b8de8c"));
        assert!(!is_antigravity_id("mcp-1-1"));
        assert!(!is_antigravity_id("antigravity"));
        assert!(reject_unwired_grok(id).is_ok());
    }
}
