//! Standalone test harness for the production autonomy modules.
#[path = "../../src-tauri/src/session_autonomy/mod.rs"]
pub mod session_autonomy;
pub use session_autonomy::*;

pub mod commands {
    pub fn no_window_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        command
    }
}
