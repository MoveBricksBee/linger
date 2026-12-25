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

fn quota_display_from_snapshot(view: &Value) -> Result<Value, String> {
    let mut windows = Vec::new();
    if let Some(groups) = view["usageGroups"].as_array() {
        for group in groups {
            let Some(label) = group["label"].as_str().filter(|label| !label.is_empty()) else { continue; };
            let Some(buckets) = group["buckets"].as_array() else { continue; };
            for bucket in buckets {
                let Some(bucket_label) = bucket["label"].as_str().filter(|label| !label.is_empty()) else { continue; };
                if let Some(mut window) = managed::quota_window(&format!("{label} · {bucket_label}"), &bucket["usedPercent"],
                    bucket["resetsAt"].as_i64(), bucket["windowDurationMins"].as_i64().and_then(|minutes| minutes.checked_mul(60))) {
                    window["pool"] = serde_json::json!(label);
                    windows.push(window);
                }
            }
        }
    }
    if windows.is_empty() && view["quotaNote"] == "共享额度未返回，仅显示原生模型余量" {
        if let Some(models) = view["models"].as_array() {
            for model in models {
                let Some(label) = model["label"].as_str().filter(|label| !label.is_empty()) else { continue; };
                if let Some(mut window) = managed::quota_window(label, &model["usedPercent"], model["resetsAt"].as_i64(), None) {
                    window["pool"] = serde_json::json!(label);
                    windows.push(window);
                }
            }
        }
        let mut observation = managed::observed_quota(windows)?;
        observation["note"] = view["quotaNote"].clone();
        return Ok(observation);
    }
    managed::observed_quota(windows)
}

pub(crate) fn display_quota(profile: &Profile) -> Result<Value, String> {
    let snapshot = desktop::registered_quota_display(profile)
        .map_err(|_| "Antigravity 额度不可用，请打开对应账号的已登录实例并重新检测".to_owned())?;
    quota_display_from_snapshot(&snapshot)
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

#[cfg(test)]
mod display_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grouped_display_preserves_each_verified_window_and_omits_missing_percent() {
        let fixture = json!({"usageGroups":[{"label":"Gemini","buckets":[
            {"label":"周额度","usedPercent":12.5,"resetsAt":1798338000,"windowDurationMins":10080},
            {"label":"5 小时额度","usedPercent":null}]
        },{"label":"Claude/GPT","buckets":[{"label":"5 小时额度","usedPercent":100,"windowDurationMins":300}]}]});
        let rows = quota_display_from_snapshot(&fixture).unwrap();
        assert_eq!(rows["windows"].as_array().unwrap().len(), 2);
        assert_eq!(rows["windows"][0]["label"], "Gemini · 周额度");
        assert_eq!(rows["windows"][0]["pool"], "Gemini");
        assert_eq!(rows["windows"][0]["remainingPercent"], 87.5);
        assert_eq!(rows["windows"][0]["durationSeconds"], 604800);
        assert_eq!(rows["windows"][1]["pool"], "Claude/GPT");
        assert_eq!(rows["windows"][1]["remainingPercent"], 0.0);
        assert!(quota_display_from_snapshot(&json!({"usageGroups":[]})).is_err());

        let fallback = json!({
            "quotaNote": "共享额度未返回，仅显示原生模型余量",
            "models": [
                {"label": "Gemini Pro", "usedPercent": 20.0, "resetsAt": 1798338000},
                {"label": "Claude Sonnet", "usedPercent": 100.0, "resetsAt": 1798338000}
            ]
        });
        let fallback_rows = quota_display_from_snapshot(&fallback).unwrap();
        assert_eq!(fallback_rows["windows"][0]["pool"], "Gemini Pro");
        assert_eq!(fallback_rows["windows"][1]["pool"], "Claude Sonnet");
    }
}
