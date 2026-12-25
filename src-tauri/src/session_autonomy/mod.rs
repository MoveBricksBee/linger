//! Durable unattended-session state, delivery, quota and verification primitives.
//! Production orchestration lives in session_autonomy_runtime; activation is explicit.
mod binding;
mod git_delivery;
pub use git_delivery::*;
mod images;
pub use images::*;
mod acceptance;
pub use acceptance::*;
mod schedules;
pub use schedules::*;
mod check_process;
pub use check_process::named_job_drained;
#[cfg(target_os = "macos")]
pub(crate) mod macos_writer;
mod protocol;
mod quota;
mod verification;
mod workspace;
pub use binding::*;
pub use quota::*;
pub use verification::*;
pub use workspace::*;
mod repository;
pub use protocol::*;
mod types;
pub use repository::{ControlAction, Repository};
pub use types::*;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod acceptance_tests;
