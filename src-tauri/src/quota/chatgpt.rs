//! ChatGPT Work usage has its own refresh/cache, independent of Cursor requests.
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use super::chatgpt_reset::{Account, Wallet};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    used_percent: Option<f64>,
    window_duration_mins: Option<i64>,
    resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    auth_mode: Option<String>,
    quota_note: Option<String>,
    account_id: Option<String>,
    user_id: Option<String>,
    email: Option<String>,
    plan: Option<String>,
    primary: Option<Window>,
    secondary: Option<Window>,
    raw_limits: Value,
    limit_reason: Value,
    updated_at: i64,
    error: Option<String>,
    rate_limit_reset_credits: Option<Wallet>,
    reset_account_tag: Option<String>,
    reset_revision: Option<String>,
    #[serde(skip)]
    reset_account: Option<Account>,
    #[serde(skip)]
    identity_stamp: Option<super::chatgpt_native::AuthStamp>,
}

fn cache() -> &'static Mutex<Snapshot> {
    static CACHE: OnceLock<Mutex<Snapshot>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Snapshot::default()))
}

pub(super) fn cached_json() -> Value {
    let mut snapshot = cache().lock().unwrap_or_else(|e| e.into_inner());
    invalidate_changed_login(&mut snapshot);
    serde_json::to_value(&*snapshot).unwrap_or(Value::Null)
}

pub(super) fn pinned_identity() -> Option<Value> {
    let mut snapshot = cache().lock().unwrap_or_else(|e| e.into_inner());
    invalidate_changed_login(&mut snapshot);
    snapshot.identity_stamp.as_ref()?;
    Some(serde_json::json!({"accountId":snapshot.account_id,"userId":snapshot.user_id}))
}

pub(super) fn execution_identity() -> Value {
    pinned_identity().unwrap_or_else(|| {
        super::chatgpt_native::read_identity()
            .unwrap_or_else(|error| serde_json::json!({"error":error}))
    })
}

fn invalidate_changed_login(snapshot: &mut Snapshot) {
    if snapshot.identity_stamp.as_ref()
        .is_some_and(|stamp| !stamp.still_current())
    {
        *snapshot = Snapshot { error: Some(super::chatgpt_native::ACCOUNT_CHANGED.into()), ..Snapshot::default() };
    }
}

pub(super) fn reset_account() -> Option<Account> {
    let mut snapshot = cache().lock().unwrap_or_else(|e| e.into_inner());
    invalidate_changed_login(&mut snapshot);
    snapshot.reset_account.clone()
}

/// Clear cached quota and reset metadata when the account identity changes so
/// stale observations from account A are never attributed to account B and no
/// reset credit is ever redeemed implicitly.
pub(super) fn invalidate_and_refresh_for_switch(expected_user_id: Option<&str>, expected_account_id: Option<&str>) {
    {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let matches = expected_user_id.is_some_and(|u| guard.user_id.as_deref() == Some(u))
            && expected_account_id.is_some_and(|a| guard.account_id.as_deref() == Some(a));
        if !matches {
            *guard = Snapshot::default();
        }
    }
    crate::bridge::request_state_push();
    #[cfg(not(test))]
    {
        let _ = std::thread::Builder::new()
            .name("chatgpt-switch-quota-refresh".into())
            .spawn(refresh_now);
    }
}

fn window(value: &Value) -> Option<Window> {
    if !value.is_object() {
        return None;
    }
    Some(Window {
        used_percent: value["used_percent"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n.min(100.0)),
        window_duration_mins: value["limit_window_seconds"]
            .as_i64()
            .filter(|n| *n > 0)
            .map(|n| n / 60),
        resets_at: value["reset_at"].as_i64().filter(|n| *n > 0),
    })
}

fn parse(value: &Value, now: i64) -> Result<Snapshot, String> {
    if value["auth_mode"] == "apiKey" {
        return Ok(Snapshot {
            auth_mode: Some("apiKey".into()),
            quota_note: value["quota_note"].as_str().map(str::to_owned),
            updated_at: now,
            ..Snapshot::default()
        });
    }
    let account_id = value["account_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("ChatGPT 未登录或账户额度不可用")?;
    Ok(Snapshot {
        auth_mode: Some("chatgpt".into()),
        quota_note: None,
        account_id: Some(account_id.into()),
        user_id: value["user_id"].as_str().filter(|id| !id.trim().is_empty()).map(str::to_owned),
        email: value["email"].as_str().map(str::to_owned),
        plan: value["plan_type"].as_str().map(str::to_owned),
        primary: window(&value["rate_limit"]["primary_window"]),
        secondary: window(&value["rate_limit"]["secondary_window"]),
        raw_limits: value["raw_limits"].clone(),
        limit_reason: value["limit_reason"].clone(),
        updated_at: now,
        error: None,
        rate_limit_reset_credits: Wallet::read(&value["reset_credits"]),
        ..Snapshot::default()
    })
}

fn apply(prev: &Snapshot, result: Result<Value, String>, now: i64) -> Snapshot {
    match result.and_then(|value| parse(&value, now)) {
        Ok(next) => next, // Replace everything on account changes or absent windows.
        Err(error) => {
            let mut next = if error.contains("未登录") || error.contains("登录已失效")
                || error == super::chatgpt_native::ACCOUNT_CHANGED
            {
                Snapshot::default()
            } else {
                prev.clone()
            };
            next.error = Some(error);
            next.reset_account_tag = None;
            next.reset_revision = None;
            next.reset_account = None;
            if next.identity_stamp.is_none() {
                next.user_id = None;
            }
            next
        }
    }
}

pub(super) fn refresh_now() {
    // Manual repair and background polling must not overwrite newer results.
    static REFRESH: Mutex<()> = Mutex::new(());
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let result = read_usage();
    let changed = {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        invalidate_changed_login(&mut guard);
        let now = crate::store::now_ms();
        let mut next = match result {
            Ok(native) => {
                let mut next = apply(&guard, Ok(native.value.clone()), now);
                next.identity_stamp = native.identity_stamp;
                if next.error.is_none() && next.auth_mode.as_deref() == Some("chatgpt") {
                    if let Some(mut account) = Account::read(&native.value, native.stamp,
                        next.rate_limit_reset_credits.clone(), now)
                    {
                        account.assign_revision(guard.reset_account.as_ref());
                        next.reset_account_tag = Some(account.login.clone());
                        if account.can_redeem() {
                            next.reset_revision = Some(account.revision.clone());
                        }
                        next.reset_account = Some(account);
                    }
                }
                next
            }
            Err(error) => apply(&guard, Err(error), now),
        };
        invalidate_changed_login(&mut next);
        let changed = *guard != next;
        *guard = next;
        changed
    };
    if changed {
        crate::bridge::request_state_push();
    }
}

fn should_retry_identity_soon(snapshot: &Snapshot) -> bool {
    snapshot.identity_stamp.is_none()
        && snapshot.auth_mode.as_deref() != Some("apiKey")
        && snapshot.error.as_deref().is_some_and(|error| {
            !error.contains("未登录")
                && !error.contains("登录已失效")
                && error != super::chatgpt_native::ACCOUNT_CHANGED
        })
}

pub(super) fn spawn_refresh() {
    std::thread::Builder::new()
        .name("chatgpt-quota-refresh".into())
        .spawn(|| {
            let mut attempt = 0u32;
            loop {
                refresh_now();
                let retry_soon = cache()
                    .lock()
                    .ok()
                    .is_some_and(|snapshot| should_retry_identity_soon(&snapshot));
                let delay = if retry_soon {
                    let secs = [5, 10, 20, 40, 60][attempt.min(4) as usize];
                    attempt = attempt.saturating_add(1);
                    secs
                } else {
                    attempt = 0;
                    60
                };
                std::thread::sleep(Duration::from_secs(delay));
            }
        })
        .ok();
}
pub(super) fn fresh_json() -> Result<Value, String> {
    let now = crate::store::now_ms();
    {
        let mut cached = cache().lock().map_err(|_| "额度缓存不可用")?;
        invalidate_changed_login(&mut cached);
        if cached.error.is_none() && cached.identity_stamp.is_some() && now >= cached.updated_at && now - cached.updated_at < 5000 {
            return serde_json::to_value(&*cached).map_err(|e| e.to_string());
        }
    }
    refresh_now();
    let mut cached = cache().lock().map_err(|_| "额度缓存不可用")?;
    invalidate_changed_login(&mut cached);
    if let Some(error) = &cached.error { Err(error.clone()) }
    else { serde_json::to_value(&*cached).map_err(|e| e.to_string()) }
}

fn read_usage() -> Result<super::chatgpt_native::NativeUsage, String> {
    let fallback = || crate::platforms::chatgpt_desktop::read_account_quota()
        .map(|value| super::chatgpt_native::NativeUsage { value, stamp: None, identity_stamp: None });
    #[cfg(any(windows, target_os = "macos"))]
    {
        match super::chatgpt_native::read() {
            Ok(value) => return Ok(value),
            Err(error) if error.contains("未登录") || error == super::chatgpt_native::ACCOUNT_CHANGED => return Err(error),
            Err(error) => return fallback().map_err(|_| error),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    fallback()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage() -> Value {
        json!({"account_id":"account-a","plan_type":"plus","rate_limit":{
            "primary_window":{"used_percent":73,"limit_window_seconds":18000,"reset_at":1792588559},
            "secondary_window":{"used_percent":11,"limit_window_seconds":604800,"reset_at":1793154522}
        }})
    }

    #[test]
    fn reads_used_percent_and_both_reset_windows() {
        let snap = parse(&usage(), 42).unwrap();
        assert_eq!(snap.primary.as_ref().unwrap().used_percent, Some(73.0));
        assert_eq!(
            snap.primary.as_ref().unwrap().window_duration_mins,
            Some(300)
        );
        assert_eq!(
            snap.secondary.as_ref().unwrap().window_duration_mins,
            Some(10080)
        );
        assert_eq!(snap.secondary.as_ref().unwrap().resets_at, Some(1793154522));
        assert_eq!(serde_json::to_value(snap).unwrap()["updatedAt"], 42);
    }

    #[test]
    fn missing_windows_are_unknown_and_new_accounts_replace_old_data() {
        let prev = parse(&usage(), 42).unwrap();
        let next = apply(
            &prev,
            Ok(json!({"account_id":"account-b","plan_type":"pro"})),
            99,
        );
        assert_eq!(next.account_id.as_deref(), Some("account-b"));
        assert!(next.primary.is_none() && next.secondary.is_none());
        assert!(window(&json!({})).unwrap().used_percent.is_none());
        assert_eq!(
            window(&json!({"used_percent":0})).unwrap().used_percent,
            Some(0.0)
        );
    }

    #[test]
    fn transient_failure_marks_old_numbers_stale_and_logout_clears_them() {
        let prev = parse(&usage(), 42).unwrap();
        let stale = apply(&prev, Err("ChatGPT 额度读取超时".into()), 99);
        assert_eq!(stale.primary, prev.primary);
        assert_eq!(stale.updated_at, 42);
        assert!(stale.error.is_some());
        let logged_out = apply(&prev, Err("ChatGPT 登录已失效，请重新登录".into()), 99);
        assert!(logged_out.primary.is_none() && logged_out.account_id.is_none());
    }

    #[test]
    fn switching_to_api_key_clears_subscription_data_without_a_login_error() {
        let prev = parse(&usage(), 42).unwrap();
        let next = apply(&prev, Ok(json!({"auth_mode":"apiKey","quota_note":"按量计费"})), 99);
        assert_eq!(next.auth_mode.as_deref(), Some("apiKey"));
        assert_eq!(next.quota_note.as_deref(), Some("按量计费"));
        assert!(next.account_id.is_none() && next.email.is_none() && next.plan.is_none());
        assert!(next.primary.is_none() && next.secondary.is_none() && next.error.is_none());
        assert!(next.raw_limits.is_null() && next.limit_reason.is_null());
        assert_eq!(next.updated_at, 99);
        assert_eq!(apply(&next, Ok(usage()), 100).auth_mode.as_deref(), Some("chatgpt"));
        assert!(apply(&next, Err("ChatGPT 未登录".into()), 101).auth_mode.is_none());
    }

    #[test]
    fn cold_start_transient_failure_retries_identity_before_normal_polling() {
        let transient = Snapshot {
            error: Some("ChatGPT 原生额度接口不可用".into()),
            ..Snapshot::default()
        };
        assert!(should_retry_identity_soon(&transient));
        let logged_out = Snapshot {
            error: Some("ChatGPT 未登录".into()),
            ..Snapshot::default()
        };
        assert!(!should_retry_identity_soon(&logged_out));
        let switching = Snapshot {
            error: Some(super::super::chatgpt_native::ACCOUNT_CHANGED.into()),
            ..Snapshot::default()
        };
        assert!(!should_retry_identity_soon(&switching));
        let api_key = Snapshot {
            auth_mode: Some("apiKey".into()),
            ..Snapshot::default()
        };
        assert!(!should_retry_identity_soon(&api_key));
    }
}
