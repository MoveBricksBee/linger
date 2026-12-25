use super::{adapter::*, engine, repository::Repository, types::*, workspace::Workspace, Result};
use crate::AppHandle;
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
static PREPARATION: Mutex<()> = Mutex::new(());
fn ensure_execute_branch(_: &Repository, _: &WorkflowRun, _: &StepDefinition) -> Result<()> {
    Ok(())
}
fn create_chatgpt_backup_session(
    app: &AppHandle,
    _: &WorkflowRun,
    _: &StepDefinition,
    _: Value,
) -> Result<String> {
    app.created.set(app.created.get() + 1);
    Ok("chatgpt-backup".into())
}
fn create_managed_backup_session(
    app: &AppHandle,
    _: &WorkflowRun,
    _: &StepDefinition,
    _: crate::client_accounts::managed::Profile,
) -> Result<String> {
    app.created.set(app.created.get() + 1);
    Ok("grok-backup".into())
}
struct Host;
static APP: Host = Host;
impl Host {
    fn get(&self) -> Option<AppHandle> {
        Some(AppHandle::new())
    }
}
pub(crate) fn user_dispatch(_: &AppHandle, _: &str) -> Option<String> {
    CURRENT.with(|v| v.borrow().clone())
}
thread_local! {
    pub(super) static CURRENT:std::cell::RefCell<Option<String>>=Default::default();
    pub(super) static DELIVERED:std::cell::RefCell<Vec<String>>=Default::default();
}
fn native(_: &str, _: Option<&str>, _: EvidenceKind, _: &str) {}
fn native_with_failure(
    _: &str,
    id: Option<&str>,
    _: EvidenceKind,
    _: &str,
    failure: Option<DeliveryFailure>,
) {
    if failure.is_some() {
        DELIVERED.with(|v| v.borrow_mut().push(id.unwrap().to_owned()));
    }
}
include!(concat!(env!("OUT_DIR"), "/runtime.rs"));
pub(crate) fn creating_step_session() -> bool {
    super::clients::CREATING.with(|v| v.get())
}
