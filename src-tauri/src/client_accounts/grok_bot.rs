use super::managed::{Adapter, Identity, Profile};
use crate::{platforms::grok_bot as native, store::Store};
use std::path::PathBuf;

pub(crate) const ADAPTER: Adapter = Adapter {
    register,
    observe,
    registration_label: "",
    login: false,
};

fn register(_: &Store, input: Option<&str>) -> Result<(Option<PathBuf>, Identity), String> {
    if input.is_some_and(|input| !input.trim().is_empty()) {
        return Err("请在 Grok Bot 中登录要登记的账号".into());
    }
    native::with_account_control(native::observe_managed_account).map(|identity| (None, identity))
}

fn observe(_: &Store, profile: &Profile) -> Result<Identity, String> {
    native::activate_managed_account(profile)
}
