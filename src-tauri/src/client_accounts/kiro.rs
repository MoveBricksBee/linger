use super::managed::{self, Adapter, Identity, Profile, QuotaQuery, QuotaWindow};
use crate::store::Store;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub(crate) const ADAPTER: Adapter = Adapter {
    register,
    observe,
    registration_label: "已登录的 KIRO_HOME 配置目录（留空使用默认目录）",
    login: false,
};

fn register(_: &Store, input: Option<&str>) -> Result<(Option<PathBuf>, Identity), String> {
    let directory = registration_directory(input)?;
    let identity = crate::platforms::acp_cli::probe_kiro_account(&directory)?;
    Ok((Some(directory), identity))
}

pub(super) fn current_identity() -> Result<(PathBuf, Identity), String> {
    let directory = registration_directory(None)?;
    let identity = crate::platforms::acp_cli::probe_current_kiro_account(&directory)?;
    Ok((directory, identity))
}

fn registration_directory(input: Option<&str>) -> Result<PathBuf, String> {
    let directory = managed::profile_directory(input, "KIRO_HOME", ".kiro")?;
    if std::env::home_dir()
        .and_then(|home| dunce::canonicalize(home).ok())
        .is_some_and(|home| home.starts_with(&directory))
    {
        return Err("请选择专用 KIRO_HOME 配置目录".into());
    }
    Ok(directory)
}

fn observe(_: &Store, profile: &Profile) -> Result<Identity, String> {
    crate::platforms::acp_cli::probe_kiro_account(directory(profile)?)
}

pub(crate) fn directory(profile: &Profile) -> Result<&Path, String> {
    profile
        .directory
        .as_deref()
        .filter(|path| path.is_dir())
        .ok_or_else(|| "Kiro CLI 登录目录不可用".into())
}

pub(crate) fn configure(cmd: &mut Command, directory: &Path) {
    cmd.env_remove("KIRO_API_KEY")
        .env("KIRO_HOME", directory)
        .env("KIRO_NO_AUTO_UPDATE", "1")
        .current_dir(directory);
}

fn text<'a>(value: &'a Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|field| {
        value[*field]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

pub(crate) fn identity(value: &Value) -> Result<Identity, String> {
    let user = value
        .get("userInfo")
        .or_else(|| value.get("user"))
        .or_else(|| value.get("account"))
        .unwrap_or(value);
    let id = text(user, &["userId", "user_id", "id"]);
    let email = text(user, &["email", "userEmail"]).filter(|email| email.contains('@'));
    let error = "Kiro CLI 执行进程未返回登录身份，请使用支持账号用量接口的 V3 并登录";
    if value["authenticated"] == false || value["loggedIn"] == false {
        return Err(error.into());
    }
    let principal = id
        .map(str::to_owned)
        .or_else(|| email.map(str::to_ascii_lowercase))
        .ok_or(error)?;
    let scope = text(user, &["profileArn"]).or_else(|| text(value, &["profileArn"]));
    let label = email
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Kiro · {principal}"));
    Ok(Identity {
        key: json!([principal, scope]).to_string(),
        label,
    })
}

pub(crate) fn quota(profile: &Profile, query: QuotaQuery<'_>) -> Option<QuotaWindow> {
    crate::platforms::acp_cli::probe_kiro_quota(profile, query)
}

fn credits_left(row: &Value) -> Option<bool> {
    let amount =
        |precise: &str, simple: &str| row.get(precise).or_else(|| row.get(simple))?.as_f64();
    let limit = amount("usageLimitWithPrecision", "usageLimit").filter(|value| *value > 0.0)?;
    let used = amount("currentUsageWithPrecision", "currentUsage").filter(|value| *value >= 0.0)?;
    Some(used < limit)
}

fn reset_at(value: &Value) -> Option<i64> {
    let timestamp = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    let now = crate::store::now_ms() / 1_000;
    let seconds = timestamp.trunc() as i64;
    (seconds > now && seconds <= now + 40 * 86_400).then_some(seconds)
}

pub(crate) fn credit_window(usage: &Value) -> Option<QuotaWindow> {
    let breakdown = usage["usageBreakdownList"].as_array()?;
    let mut credits = breakdown
        .iter()
        .filter(|row| matches!(row["resourceType"].as_str(), Some("CREDIT" | "CREDITS")));
    let plan = credits.next()?;
    if credits.next().is_some() {
        return None;
    }
    let reset = reset_at(
        usage
            .get("nextDateReset")
            .or_else(|| plan.get("nextDateReset"))?,
    )?;
    if credits_left(plan)? {
        return Some(QuotaWindow {
            available: true,
            resets_at: reset,
        });
    }

    // Credits purchased or granted separately can keep a capped subscription
    // usable. A partial response cannot establish exhaustion.
    if usage["overageConfiguration"]["overageStatus"] != "DISABLED" || breakdown.len() != 1 {
        return None;
    }
    for scope in [usage, plan] {
        for name in [
            "overageCredits",
            "addOnMetadata",
            "addOns",
            "bonuses",
            "bonusUsageList",
        ] {
            if !scope[name].is_null() && !scope[name].as_array().is_some_and(Vec::is_empty) {
                return None;
            }
        }
        let trial = &scope["freeTrialInfo"];
        if !trial.is_null()
            && !matches!(
                trial["freeTrialStatus"].as_str(),
                Some("EXPIRED" | "INACTIVE" | "DEACTIVATED")
            )
        {
            return None;
        }
    }
    Some(QuotaWindow {
        available: false,
        resets_at: reset,
    })
}

pub(crate) fn exhausted_error(error: &Value) -> bool {
    let data = &error["data"];
    error["code"]
        .as_i64()
        .is_some_and(|code| code < 0 && code != -32000)
        && ["kind", "errorType"].iter().any(|field| {
            matches!(
                data[*field].as_str(),
                Some("monthlyLimitReached" | "MonthlyLimitReached")
            )
        })
}
