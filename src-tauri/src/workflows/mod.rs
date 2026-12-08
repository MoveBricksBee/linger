//! Cross-client workflow core. Deliberately independent of Cursor batch jobs.
//!
//! Transactional scheduling, native client ingress, isolated snapshots and
//! desktop/mobile controls. Live certification is reported separately.
#![allow(dead_code)]

pub mod adapter;
pub mod antigravity;
pub mod commands;
pub mod context;
mod conversation;
mod desktop_clients;
pub mod engine;
pub(crate) mod project_groups;
mod executor_report;
#[cfg(debug_assertions)]
pub mod harness;
pub mod repository;
pub mod result;
mod review_evidence;
pub mod runtime;
mod stop_retry;
pub mod types;
pub mod verification;
pub mod workspace;

#[cfg(test)]
mod tests;

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_CONTEXT_CHARS: usize = 80_000;

pub type Result<T> = std::result::Result<T, String>;
