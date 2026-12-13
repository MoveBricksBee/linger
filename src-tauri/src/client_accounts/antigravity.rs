use super::managed::{self, Adapter, Identity, Profile, QuotaQuery, QuotaWindow};
use super::Client;
use crate::{platforms::antigravity_desktop as desktop, store::Store};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const ADAPTER: Adapter = Adapter {
    register,
    observe,
    registration_label: "包含 DevToolsActivePort 的实例目录（留空使用当前实例）",
    login: false,
};

pub(super) fn current_identity() -> Result<(u16, Identity), String> {
    let port = desktop::cdp_port();
    let identity = parse_identity(&desktop::current_account_identity(port)?)?;
    if desktop::cdp_port() != port {
        return Err("Antigravity 实例已变化，请重新检测".into());
    }
    Ok((port, identity))
}

fn register(_: &Store, input: Option<&str>) -> Result<(Option<PathBuf>, Identity), String> {
    let directory = input
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .map(|directory| {
            if !directory.is_absolute() || !directory.is_dir() {
                return Err("请选择 Antigravity 本机实例目录".to_owned());
            }
            dunce::canonicalize(directory).map_err(|_| "无法打开 Antigravity 实例目录".into())
        })
        .transpose()?;
    let identity = parse_identity(&desktop::account_identity(port(directory.as_deref())?)?)?;
    Ok((directory, identity))
}

fn observe(_: &Store, profile: &Profile) -> Result<Identity, String> {
    parse_identity(&desktop::account_identity(port(
        profile.directory.as_deref(),
    )?)?)
}

pub(crate) fn port(directory: Option<&Path>) -> Result<u16, String> {
    let Some(directory) = directory else {
        return Ok(desktop::cdp_port());
    };
    let file = directory.join("DevToolsActivePort");
    if !fs::metadata(&file).is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 1024) {
        return Err("Antigravity 实例缺少有效的 DevToolsActivePort，请打开对应窗口".into());
    }
    fs::read_to_string(file)
        .ok()
        .and_then(|value| value.lines().next()?.trim().parse::<u16>().ok())
        .filter(|port| *port > 0)
        .ok_or_else(|| "Antigravity 实例端口不可用，请重新打开窗口".into())
}

fn parse_identity(value: &Value) -> Result<Identity, String> {
    let key = value["key"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or("Antigravity 未返回当前登录身份")?;
    let label = value["label"]
        .as_str()
        .filter(|label| !label.is_empty())
        .ok_or("Antigravity 未返回账号标签")?;
    Ok(Identity {
        key: key.into(),
        label: label.into(),
    })
}

pub(crate) fn verify(profile: &Profile, value: &Value) -> Result<(), String> {
    managed::verify_identity(Client::Antigravity, profile, parse_identity(value)?)
}

pub(crate) fn quota(profile: &Profile, query: QuotaQuery<'_>) -> Option<QuotaWindow> {
    let view = desktop::managed_quota(profile, query).ok()?;
    let now = crate::store::now_ms() / 1_000;
    let mut exhausted_until = None;
    let mut usable_until = i64::MAX;
    for window in view["windows"].as_array()?.iter() {
        let reset = window["resetsAt"].as_i64().filter(|reset| *reset > now)?;
        let used = window["usedPercent"]
            .as_f64()
            .filter(|used| (0.0..=100.0).contains(used))?;
        usable_until = usable_until.min(reset);
        if used == 100.0 {
            exhausted_until = exhausted_until.max(Some(reset));
        }
    }
    if let Some(resets_at) = exhausted_until {
        // Baseline exhaustion can still use purchased AI credits. The exact
        // native compose rejection confirms that path was unavailable.
        return query.rejected.then_some(QuotaWindow {
            available: false,
            resets_at,
        });
    }
    (view["model"]["disabled"] == false && usable_until != i64::MAX).then_some(QuotaWindow {
        available: true,
        resets_at: usable_until,
    })
}
