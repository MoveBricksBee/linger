//! Team configuration has its own lazy host, protocol and database.
//! Actual native execution is user-started and gated by local process certification.
mod candidates;
mod autonomous;
mod amendments;
mod semantic_plan;
mod integration;
mod collaboration;
pub(crate) mod decisions;
pub mod commands;
mod controller;
mod defects;
mod delivery;
mod host;
pub(crate) mod mobile;
mod native_env;
mod native_client;
mod native_certification;
mod native_job;
mod native_protocol;
mod native_rpc;
mod native_turn;
mod native_quality;
mod native_service;
mod native_plan;
mod native_engine;
mod operator;
mod pipeline;
mod projects;
mod quality;
mod repository;
mod run_types;
mod scheduler;
mod types;
pub(crate) mod window_lease;
mod workspace;

pub use host::{run_host, Runtime};
pub type Result<T> = std::result::Result<T, String>;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod controller_tests;
#[cfg(test)]
mod native_live_tests;
#[cfg(test)]
mod autonomous_live_tests;
