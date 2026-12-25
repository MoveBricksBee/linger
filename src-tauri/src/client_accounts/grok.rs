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
    registration_label: "GROK_HOME 配置目录（留空使用默认目录）",
    login: true,
};

fn register(_: &Store, input: Option<&str>) -> Result<(Option<PathBuf>, Identity), String> {
    let directory = managed::profile_directory(input, "GROK_HOME", ".grok")?;
    let identity = crate::platforms::grok::probe_account(&directory)?;
    Ok((Some(directory), identity))
}

pub(super) fn current_identity() -> Result<(PathBuf, Identity), String> {
    let directory = managed::profile_directory(None, "GROK_HOME", ".grok")?;
    let identity = crate::platforms::grok::probe_current_account(&directory)?;
    Ok((directory, identity))
}

pub(super) fn prefer_native_observation() -> bool {
    #[cfg(test)]
    {
        false
    }
    #[cfg(not(test))]
    {
        managed::profile_directory(None, "GROK_HOME", ".grok")
            .is_ok_and(|directory| crate::platforms::grok::is_unified_build_installed(&directory))
    }
}

// The unified CLI's native about/whoami can report a signed-in account even
// when ACP auth/info only returns cached_token and no verified principal.
// This is a display observation, never an identity for session routing.
pub(super) fn current_login_observation(build: bool) -> Result<crate::platforms::grok::NativeLoginObservation, String> {
    current_login_observation_with_budget(build, std::time::Duration::from_secs(48))
}

// The authenticated phone relay waits up to 30s for a desktop response.
// Leave time for transport and final pairing/revision validation, even when
// another selector's native read is already underway.
pub(super) fn current_quota_observation(build: bool) -> Result<crate::platforms::grok::NativeLoginObservation, String> {
    current_login_observation_with_budget(build, std::time::Duration::from_secs(25))
}

fn current_login_observation_with_budget(build: bool, budget: std::time::Duration) -> Result<crate::platforms::grok::NativeLoginObservation, String> {
    // Acceptance tests must not probe an account on the developer's machine.
    #[cfg(test)]
    {
        let _ = (build, budget);
        Err("测试环境没有原生登录状态".into())
    }
    #[cfg(not(test))]
    {
        let directory = managed::profile_directory(None, "GROK_HOME", ".grok")?;
        crate::platforms::grok::native_login_observation(&directory, build, budget)
    }
}

fn observe(_: &Store, profile: &Profile) -> Result<Identity, String> {
    crate::platforms::grok::probe_account(directory(profile)?)
}

pub(crate) fn directory(profile: &Profile) -> Result<&Path, String> {
    profile
        .directory
        .as_deref()
        .filter(|path| path.is_dir())
        .ok_or("Grok CLI 登录目录不可用".into())
}

pub(crate) fn configure(command: &mut Command, directory: &Path) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("GROK_") || upper.starts_with("XAI_") {
            command.env_remove(name);
        }
    }
    command
        .env("GROK_HOME", directory)
        .env("GROK_DISABLE_API_KEY_AUTH", "1")
        .env("GROK_DISABLE_AUTOUPDATER", "1");
}

pub(crate) fn identity(value: &Value) -> Result<Identity, String> {
    let field = |name| {
        value[name]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let error = "Grok CLI 未返回浏览器登录身份，请核对客户端版本和登录状态";
    if value.as_object().is_some_and(|fields| {
        fields.get("methodId").is_some_and(Value::is_null) &&
        fields.get("email").is_some_and(Value::is_null)
    }) {
        return Err("Grok CLI 默认配置尚未登录，请先完成浏览器登录再重新检测".into());
    }
    let method = field("methodId").ok_or(error)?;
    if method == "xai.api_key" {
        return Err("Grok CLI 当前使用 API Key，不会登记为浏览器登录账号".into());
    }
    let email = field("email")
        .filter(|email| email.contains('@'))
        .ok_or(error)?;
    let team = field("teamId");
    let key = json!([
        method,
        email.to_ascii_lowercase(),
        field("principalType"),
        field("principalId"),
        team,
        field("organizationId")
    ])
    .to_string();
    let label = field("teamName")
        .or_else(|| field("organizationName"))
        .map_or_else(|| email.to_owned(), |team| format!("{email} · {team}"));
    Ok(Identity { key, label })
}

fn quota_display_from_billing(billing: &Value) -> Result<Value, String> {
    let config = billing.get("config").filter(|value| value.is_object()).unwrap_or(billing);
    let period = &config["currentPeriod"];
    let start = period["start"].as_str().and_then(crate::quota::parse_rfc3339_ms);
    let end = period["end"].as_str().and_then(crate::quota::parse_rfc3339_ms);
    let duration = start.zip(end).and_then(|(start, end)| end.checked_sub(start)).map(|duration| duration / 1000);
    let label = if duration.is_some_and(|seconds| (6*86_400..=8*86_400).contains(&seconds)) { "共享周额度" } else { "套餐额度" };
    let windows = managed::quota_window(label, &config["creditUsagePercent"], end.map(|time| time / 1000), duration).into_iter().collect();
    managed::observed_quota(windows)
}

pub(crate) fn display_quota(profile: &Profile) -> Result<Value, String> {
    let (billing, _) = crate::platforms::grok::read_billing_display(directory(profile)?, Some(profile))?;
    quota_display_from_billing(&billing)
}

pub(crate) fn quota(profile: &Profile, query: QuotaQuery<'_>) -> Option<QuotaWindow> {
    crate::platforms::grok::probe_account_quota(profile, query)
}

pub(crate) fn included_model(catalog: &Value, requested: &str) -> bool {
    let catalog = catalog.get("result").unwrap_or(catalog);
    let wanted = if requested.is_empty() {
        catalog["currentModelId"].as_str().unwrap_or("")
    } else {
        requested
    };
    // The shared consumer allowance covers these first-party models. Other
    // models may use API billing, prepaid credits, or a separate team allowance.
    if !matches!(
        wanted,
        "grok-4.5" | "grok-4.6" | "grok-4.7" | "composer-2.5" | "composer-2.5-fast"
    ) {
        return false;
    }
    catalog["availableModels"].as_array().is_some_and(|models| {
        models.iter().any(|row| {
            row["modelId"] == wanted && row["disabled"] != true && row["_meta"]["disabled"] != true
        })
    })
}

pub(crate) fn credit_window(billing: &Value, auto_topup: Option<&Value>) -> Option<QuotaWindow> {
    let config = billing.get("config")?;
    if config["isUnifiedBillingUser"] != true {
        return None;
    }
    let now = crate::store::now_ms();
    let start = crate::quota::parse_rfc3339_ms(config["currentPeriod"]["start"].as_str()?)?;
    let end = crate::quota::parse_rfc3339_ms(config["currentPeriod"]["end"].as_str()?)?;
    let resets_at = end / 1000;
    if start > now || end <= now || end.saturating_sub(start) > 45 * 86_400_000 {
        return None;
    }
    let used = config["creditUsagePercent"]
        .as_f64()
        .filter(|value| (0.0..=100.0).contains(value))?;
    if used < 100.0 {
        return Some(QuotaWindow {
            available: true,
            resets_at,
        });
    }
    let cents = |field: &str| {
        let value = config[field].as_object()?;
        match value.get("val") {
            Some(value) => value.as_i64(),
            None => Some(0),
        }
    };
    let has_no_prepaid_credit = cents("prepaidBalance").is_some_and(|balance| balance <= 0);
    let auto_topup_off = auto_topup.is_some_and(|value| {
        value
            .get("rule")
            .is_some_and(|rule| rule.is_null() || rule["enabled"] == false)
    });
    let on_demand_unavailable = billing["on_demand_enabled"] == false
        || cents("onDemandUsed")
            .zip(cents("onDemandCap"))
            .is_some_and(|(used, cap)| used >= cap);
    (has_no_prepaid_credit && auto_topup_off && on_demand_unavailable).then_some(QuotaWindow {
        available: false,
        resets_at,
    })
}

pub(crate) fn exhausted_error(error: &Value) -> bool {
    let detail = &error["data"];
    let code = "subscription:free-usage-exhausted";
    error["code"] == -32003
        && (detail["code"] == code
            || detail
                .as_str()
                .or_else(|| detail["message"].as_str())
                .is_some_and(|message| message.starts_with(code)))
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[test]
    fn billing_display_only_uses_verified_shared_pool() {
        let data = json!({"config":{"creditUsagePercent":24.5,"currentPeriod":{"start":"2026-12-20T12:00:00Z","end":"2026-12-27T12:00:00Z"},"productUsage":[{"product":"GrokBuild","usagePercent":0}]}});
        let quota = quota_display_from_billing(&data).unwrap();
        assert_eq!(quota["windows"][0]["remainingPercent"], 75.5);
        assert_eq!(quota["windows"][0]["durationSeconds"], 604800);
        assert_eq!(quota["windows"][0]["label"], "共享周额度");
        assert!(quota_display_from_billing(&json!({"config":{"currentPeriod":data["config"]["currentPeriod"],"productUsage":[{"usagePercent":0}]}})).is_err());
        assert!(quota_display_from_billing(&json!({"config":{"creditUsagePercent":-1}})).is_err());
    }

    #[test]
    fn distinguishes_grok_signed_out_api_key_and_unknown_schema() {
        assert!(identity(&json!({"methodId":null,"email":null})).err().expect("fixture must be rejected").contains("尚未登录"));
        assert!(identity(&json!({"methodId":"xai.api_key"})).err().expect("fixture must be rejected").contains("API Key"));
        assert!(!identity(&json!({})).err().expect("fixture must be rejected").contains("尚未登录"));
        assert!(identity(&json!({"methodId":"oauth","email":"someone@example.test"})).is_ok());
    }
}
