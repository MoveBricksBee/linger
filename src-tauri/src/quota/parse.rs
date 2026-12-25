//! 把 `GET https://cursor.com/api/usage-summary` 收成界面用的几个数。
//!
//! 字段名以 `docs/plans/fixtures/usage-summary.json` 为准。缺百分比时不编造 0。
//! Grok CLI 账户额度来自 `billing?format=credits`：`creditUsagePercent` 已是 0–100，
//! 不用 `productUsage` 里的百分比顶上；周期存在不代表已用额度为 0。

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedQuota {
    pub plan: Option<String>,
    pub used: Option<i64>,
    pub limit: Option<i64>,
    /// Exact plan usage for scheduling. percent is only the rounded UI value.
    pub plan_percent: Option<f64>,
    pub percent: Option<i64>,
    pub auto_percent: Option<i64>,
    pub api_percent: Option<i64>,
    pub on_demand_used: Option<i64>,
    pub on_demand_enabled: Option<bool>,
    pub on_demand_limit: Option<i64>,
    pub on_demand_remaining: Option<i64>,
    pub cycle_start: Option<String>,
    pub cycle_end: Option<String>,
}

impl ParsedQuota {
    /// Unknown usage must neither manufacture a refusal nor release a waiting run.
    pub(crate) fn available(&self) -> Option<bool> {
        let percent = self.plan_percent?;
        let enabled = self.on_demand_enabled?;
        if percent < 100.0 { return Some(true); }
        if !enabled { return Some(false); }
        let balance = self.on_demand_remaining.map(|remaining| remaining > 0);
        let cap = self.on_demand_used.zip(self.on_demand_limit)
            .filter(|(used, limit)| *used >= 0 && *limit >= 0)
            .map(|(used, limit)| used < limit);
        match (balance, cap) {
            (Some(a), Some(b)) if a != b => None,
            _ => balance.or(cap),
        }
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.available() == Some(false)
    }

    pub(crate) fn reset_at_ms(&self) -> Option<i64> {
        self.cycle_end
            .as_deref()
            .and_then(super::parse_rfc3339_ms)
    }
}

/// Grok Bot 每周额度。没有包含额度时百分比留空，界面不画这一行。
#[derive(Debug, Clone, PartialEq)]
pub struct SandQuota {
    pub percent: Option<i64>,
    pub period_start: Option<String>,
    pub reset_at: Option<String>,
}

pub fn parse_usage_summary(json: &Value) -> Result<ParsedQuota, String> {
    let plan_node = json
        .get("individualUsage")
        .and_then(|v| v.get("plan"))
        .ok_or_else(|| "用量接口的响应里没有套餐用量".to_string())?;
    let used = plan_node.get("used").and_then(Value::as_i64);
    let limit = plan_node.get("limit").and_then(Value::as_i64);
    let plan_percent = plan_node.get("totalPercentUsed").and_then(number_f64)
        .filter(|value| *value >= 0.0)
        .or_else(|| used.zip(limit).filter(|(u, l)| *u >= 0 && *l > 0)
            .map(|(u, l)| u as f64 / l as f64 * 100.0));
    let percent = plan_percent.map(round_percent);
    let on_demand = json
        .get("individualUsage")
        .and_then(|v| v.get("onDemand"));
    let on_demand_used = on_demand.and_then(|v| v.get("used")).and_then(Value::as_i64);
    let on_demand_enabled = on_demand.and_then(|v| v.get("enabled")).and_then(Value::as_bool);
    let on_demand_limit = on_demand.and_then(|v| v.get("limit")).and_then(Value::as_i64);
    let on_demand_remaining = on_demand.and_then(|v| v.get("remaining")).and_then(Value::as_i64);
    Ok(ParsedQuota {
        plan_percent,
        plan: json
            .get("membershipType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        used,
        limit,
        percent,
        auto_percent: plan_node
            .get("autoPercentUsed")
            .and_then(Value::as_f64)
            .map(round_percent),
        api_percent: plan_node
            .get("apiPercentUsed")
            .and_then(Value::as_f64)
            .map(round_percent),
        on_demand_used,
        on_demand_enabled,
        on_demand_limit,
        on_demand_remaining,
        cycle_start: iso_field(json, "billingCycleStart"),
        cycle_end: iso_field(json, "billingCycleEnd"),
    })
}

/// Grok CLI 账户额度。没有周期时 `percent` 留空，不用产品用量顶上。
/// 缺少 `creditUsagePercent` 时仍为未知，周期时间不证明额度为零。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GrokQuota {
    pub plan: Option<String>,
    pub used: Option<i64>,
    pub limit: Option<i64>,
    pub percent: Option<i64>,
    pub period: Option<String>,
    pub cycle_start: Option<String>,
    pub cycle_end: Option<String>,
    pub on_demand_used: Option<i64>,
    pub on_demand_cap: Option<i64>,
}

pub fn parse_grok_billing(json: &Value) -> Result<GrokQuota, String> {
    if !json.is_object() {
        return Err("Grok 额度的响应无法解析".into());
    }
    let root = match json.get("config") {
        Some(cfg) if cfg.is_object() => cfg,
        _ => json,
    };
    let percent = root
        .get("creditUsagePercent")
        .and_then(number_f64)
        .filter(|value| value.is_finite() && (0.0..=100.0).contains(value))
        .map(round_percent);
    let used = first_money(root, &["used", "includedUsed", "totalUsed"]);
    let limit = first_money(root, &["limit", "monthlyLimit", "maxAmountPerMonth"]);
    let on_demand_used = root.get("onDemandUsed").and_then(money_i64);
    let on_demand_cap = root.get("onDemandCap").and_then(money_i64);
    let period = period_token(root);
    let (cycle_start, cycle_end) = cycle_bounds(root);
    let plan = product_plan(root);
    let quota = GrokQuota {
        plan,
        used,
        limit,
        percent,
        period,
        cycle_start,
        cycle_end,
        on_demand_used,
        on_demand_cap,
    };
    if !grok_usable(&quota) {
        if let Some(err) = grok_error_text(json).or_else(|| {
            if !std::ptr::eq(json, root) {
                grok_error_text(root)
            } else {
                None
            }
        }) {
            return Err(err);
        }
    }
    Ok(quota)
}

fn grok_usable(quota: &GrokQuota) -> bool {
    quota.percent.is_some()
        || quota.used.is_some()
        || quota.limit.is_some()
        || quota.cycle_start.is_some()
        || quota.cycle_end.is_some()
        || quota.period.is_some()
        || quota.plan.is_some()
        || quota.on_demand_used.is_some_and(|n| n != 0)
        || quota.on_demand_cap.is_some_and(|n| n != 0)
}

fn grok_error_text(value: &Value) -> Option<String> {
    let err = value.get("error")?;
    let raw = err
        .as_str()
        .or_else(|| err.get("message").and_then(Value::as_str))?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let count = raw.chars().count();
    if count <= 180 {
        return Some(raw.to_string());
    }
    let mut clipped: String = raw.chars().take(180).collect();
    clipped.push('…');
    Some(clipped)
}

fn period_token(root: &Value) -> Option<String> {
    let from_period = root
        .get("currentPeriod")
        .filter(|v| v.is_object())
        .and_then(|v| iso_field(v, "type"));
    if from_period.is_some() {
        return from_period;
    }
    root.get("billingCycle")
        .filter(|v| v.is_object())
        .and_then(|v| iso_field(v, "type"))
}

fn cycle_bounds(root: &Value) -> (Option<String>, Option<String>) {
    if let Some(period) = root.get("currentPeriod").filter(|v| v.is_object()) {
        let start = iso_field(period, "start");
        let end = iso_field(period, "end");
        if start.is_some() || end.is_some() {
            return (start, end);
        }
    }
    if let Some(cycle) = root.get("billingCycle").filter(|v| v.is_object()) {
        let start = iso_field(cycle, "start");
        let end = iso_field(cycle, "end");
        if start.is_some() || end.is_some() {
            return (start, end);
        }
    }
    let start =
        iso_field(root, "billingPeriodStart").or_else(|| iso_field(root, "billingCycleStart"));
    let end = iso_field(root, "billingPeriodEnd").or_else(|| iso_field(root, "billingCycleEnd"));
    (start, end)
}

fn product_plan(root: &Value) -> Option<String> {
    let items = root.get("productUsage")?.as_array()?;
    let mut names = items.iter().filter_map(|item| {
        item.get("product")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    let first = names.next()?;
    if names.next().is_some() {
        None
    } else {
        Some(first)
    }
}

fn first_money(root: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| root.get(*key).and_then(money_i64))
}

fn money_i64(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    if let Some(n) = value.as_f64().filter(|n| n.is_finite()) {
        return Some(n.round() as i64);
    }
    value.get("val").and_then(money_i64)
}

pub fn parse_sand_status(json: &Value) -> SandQuota {
    // Explicit false => no included Bot quota (hide %). Missing flag => still read usagePercent if present.
    // Explicit false / includedLimitZero => no included Bot quota (hide %).
    // Missing flag => still read usagePercent if present.
    let included = json.get("hasNonZeroIncludedLimit").and_then(Value::as_bool);
    let included_zero = json
        .get("includedLimitZero")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let percent = match (included, included_zero) {
        (Some(false), _) | (_, true) => None,
        _ => json
            .get("usagePercent")
            .and_then(number_f64)
            .map(round_percent),
    };
    SandQuota {
        percent,
        period_start: iso_field(json, "currentPeriodStart"),
        reset_at: iso_field(json, "nextResetTimestampUtc").or_else(|| iso_field(json, "nextReset")),
    }
}

fn number_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))
        .filter(|n| n.is_finite())
}

fn iso_field(json: &Value, key: &str) -> Option<String> {
    json.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn round_percent(value: f64) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    let rounded = value.round() as i64;
    rounded.clamp(0, 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_rounded_usage_and_billing_dates() {
        let sample = serde_json::json!({
            "membershipType": "pro",
            "billingCycleStart": "2025-01-01T00:00:00.000Z",
            "billingCycleEnd": "2025-02-01T00:00:00.000Z",
            "individualUsage": {
                "plan": {
                    "used": 267,
                    "limit": 800,
                    "totalPercentUsed": 33.375,
                    "autoPercentUsed": 16.7,
                    "apiPercentUsed": 100
                },
                "onDemand": { "used": 48 }
            }
        });
        let parsed = parse_usage_summary(&sample).unwrap();
        assert_eq!(parsed.plan.as_deref(), Some("pro"));
        assert_eq!(parsed.used, Some(267));
        assert_eq!(parsed.limit, Some(800));
        assert_eq!(parsed.percent, Some(33));
        assert_eq!(parsed.auto_percent, Some(17));
        assert_eq!(parsed.api_percent, Some(100));
        assert_eq!(parsed.on_demand_used, Some(48));
        assert_eq!(
            parsed.cycle_start.as_deref(),
            Some("2025-01-01T00:00:00.000Z")
        );
        assert_eq!(
            parsed.cycle_end.as_deref(),
            Some("2025-02-01T00:00:00.000Z")
        );
    }

    #[test]
    fn missing_plan_is_an_error() {
        let err = parse_usage_summary(&serde_json::json!({"membershipType": "pro"})).unwrap_err();
        assert!(err.contains("没有套餐用量"));
    }

    #[test]
    fn sand_percent_and_period_without_inventing_reset() {
        let parsed = parse_sand_status(&serde_json::json!({
            "currentPeriodStart": "2026-09-24T00:00:00Z",
            "usagePercent": 0,
            "hasNonZeroIncludedLimit": true
        }));
        assert_eq!(parsed.percent, Some(0));
        assert_eq!(parsed.period_start.as_deref(), Some("2026-09-24T00:00:00Z"));
        assert_eq!(parsed.reset_at, None);
    }

    #[test]
    fn sand_without_included_limit_hides_percent() {
        let parsed = parse_sand_status(&serde_json::json!({
            "usagePercent": 40,
            "hasNonZeroIncludedLimit": false,
            "nextResetTimestampUtc": "2026-10-01T00:00:00Z"
        }));
        assert_eq!(parsed.percent, None);
        assert_eq!(parsed.reset_at.as_deref(), Some("2026-10-01T00:00:00Z"));
    }

    #[test]
    fn sand_missing_included_flag_still_reads_percent() {
        let parsed = parse_sand_status(&serde_json::json!({
            "usagePercent": 18.4,
            "currentPeriodStart": "2026-09-24T00:00:00Z"
        }));
        assert_eq!(parsed.percent, Some(18));
        assert_eq!(parsed.period_start.as_deref(), Some("2026-09-24T00:00:00Z"));
    }

    #[test]
    fn falls_back_to_used_over_limit() {
        let parsed = parse_usage_summary(&serde_json::json!({
            "membershipType": "pro",
            "individualUsage": { "plan": { "used": 1, "limit": 4 } }
        }))
        .unwrap();
        assert_eq!(parsed.percent, Some(25));
    }

    #[test]
    fn grok_nested_credits_keep_period_dates_over_billing_window() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "config": {
                "currentPeriod": {
                    "type": "USAGE_PERIOD_TYPE_WEEKLY",
                    "start": "2026-09-26T05:26:07.786043+00:00",
                    "end": "2026-10-03T05:26:07.786043+00:00"
                },
                "creditUsagePercent": 8.0,
                "onDemandCap": {"val": 0},
                "onDemandUsed": {"val": 0},
                "productUsage": [{"product": "GrokBuild", "usagePercent": 99}],
                "billingPeriodStart": "2026-01-01T00:00:00Z",
                "billingPeriodEnd": "2026-02-01T00:00:00Z"
            }
        }))
        .unwrap();
        assert_eq!(parsed.percent, Some(8));
        assert_eq!(parsed.period.as_deref(), Some("USAGE_PERIOD_TYPE_WEEKLY"));
        assert_eq!(
            parsed.cycle_start.as_deref(),
            Some("2026-09-26T05:26:07.786043+00:00")
        );
        assert_eq!(
            parsed.cycle_end.as_deref(),
            Some("2026-10-03T05:26:07.786043+00:00")
        );
        assert_eq!(parsed.on_demand_used, Some(0));
        assert_eq!(parsed.on_demand_cap, Some(0));
        assert_eq!(parsed.plan.as_deref(), Some("GrokBuild"));
        assert_eq!(parsed.used, None);
        assert_eq!(parsed.limit, None);
    }

    #[test]
    fn grok_flat_body_rounds_percent_and_reads_money() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "creditUsagePercent": 12.4,
            "used": {"val": 3},
            "monthlyLimit": 40,
            "onDemandUsed": 1,
            "onDemandCap": {"val": 100},
            "billingCycle": {
                "type": "USAGE_PERIOD_TYPE_MONTHLY",
                "start": "2026-09-01T00:00:00Z",
                "end": "2026-10-01T00:00:00Z"
            }
        }))
        .unwrap();
        assert_eq!(parsed.percent, Some(12));
        assert_eq!(parsed.used, Some(3));
        assert_eq!(parsed.limit, Some(40));
        assert_eq!(parsed.on_demand_used, Some(1));
        assert_eq!(parsed.on_demand_cap, Some(100));
        assert_eq!(parsed.period.as_deref(), Some("USAGE_PERIOD_TYPE_MONTHLY"));
    }

    #[test]
    fn grok_new_window_without_percent_stays_unknown() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "config": {
                "currentPeriod": {
                    "type": "USAGE_PERIOD_TYPE_WEEKLY",
                    "start": "2026-10-03T05:26:07.786043+00:00",
                    "end": "2026-10-10T05:26:07.786043+00:00"
                },
                "onDemandCap": {"val": 0},
                "onDemandUsed": {"val": 0},
                "isUnifiedBillingUser": true,
                "prepaidBalance": {"val": 0},
                "billingPeriodStart": "2026-10-03T05:26:07.786043+00:00",
                "billingPeriodEnd": "2026-10-10T05:26:07.786043+00:00"
            }
        }))
        .unwrap();
        assert_eq!(parsed.percent, None);
        assert_eq!(parsed.period.as_deref(), Some("USAGE_PERIOD_TYPE_WEEKLY"));
        assert_eq!(
            parsed.cycle_start.as_deref(),
            Some("2026-10-03T05:26:07.786043+00:00")
        );
        assert_eq!(parsed.on_demand_used, Some(0));
        assert_eq!(parsed.plan, None);
    }

    #[test]
    fn grok_period_with_error_does_not_become_zero() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "error": "nope",
            "currentPeriod": {
                "type": "USAGE_PERIOD_TYPE_WEEKLY",
                "start": "2026-10-03T00:00:00Z",
                "end": "2026-10-10T00:00:00Z"
            }
        }))
        .unwrap();
        assert_eq!(parsed.percent, None);
        assert!(parsed.period.is_some());
    }

    #[test]
    fn grok_product_usage_does_not_fill_the_percent() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "productUsage": [{"product": "GrokBuild", "usagePercent": 99}]
        }))
        .unwrap();
        assert_eq!(parsed.percent, None);
        assert_eq!(parsed.plan.as_deref(), Some("GrokBuild"));
    }

    #[test]
    fn grok_error_only_body_is_an_error() {
        let err = parse_grok_billing(&serde_json::json!({"error": "Authentication required"}))
            .unwrap_err();
        assert!(err.contains("Authentication required"));
        let err =
            parse_grok_billing(&serde_json::json!({"error": {"message": "sign in"}})).unwrap_err();
        assert_eq!(err, "sign in");
    }

    #[test]
    fn grok_error_with_percent_keeps_the_number() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "error": "nope",
            "creditUsagePercent": 3
        }))
        .unwrap();
        assert_eq!(parsed.percent, Some(3));
    }

    #[test]
    fn grok_two_products_leave_plan_empty() {
        let parsed = parse_grok_billing(&serde_json::json!({
            "creditUsagePercent": 1,
            "productUsage": [{"product": "A"}, {"product": "B"}]
        }))
        .unwrap();
        assert_eq!(parsed.plan, None);
        assert_eq!(parsed.percent, Some(1));
    }

    #[test]
    fn grok_zero_on_demand_does_not_hide_an_error() {
        let err = parse_grok_billing(&serde_json::json!({
            "error": "nope",
            "onDemandUsed": {"val": 0},
            "onDemandCap": {"val": 0}
        }))
        .unwrap_err();
        assert!(err.contains("nope"));
    }

    #[test]
    fn grok_empty_object_stays_empty() {
        let parsed = parse_grok_billing(&serde_json::json!({})).unwrap();
        assert_eq!(parsed, GrokQuota::default());
    }

    #[test]
    fn grok_non_object_cannot_parse() {
        let err = parse_grok_billing(&serde_json::json!([])).unwrap_err();
        assert!(err.contains("无法解析"));
    }

    #[test]
    fn cursor_exhausted_requires_full_plan_and_unusable_on_demand() {
        let base = |percent, on_demand| {
            serde_json::json!({
                "membershipType": "pro",
                "billingCycleEnd": "2026-12-31T00:00:00.000Z",
                "individualUsage": {
                    "plan": { "totalPercentUsed": percent },
                    "onDemand": on_demand
                }
            })
        };
        assert!(!parse_usage_summary(&base(99, serde_json::json!({"enabled": false}))).unwrap().is_exhausted());
        assert!(!parse_usage_summary(&base(100, serde_json::json!({"enabled": true, "used": 100, "limit": null}))).unwrap().is_exhausted());
        assert!(!parse_usage_summary(&base(100, serde_json::json!({"enabled": true, "used": 100, "limit": 500}))).unwrap().is_exhausted());
        assert!(!parse_usage_summary(&base(100, serde_json::Value::Null)).unwrap().is_exhausted());
        let off = parse_usage_summary(&base(100, serde_json::json!({"enabled": false}))).unwrap();
        assert!(off.is_exhausted());
        assert!(off.reset_at_ms().is_some());
        let capped = parse_usage_summary(&base(100, serde_json::json!({"enabled": true, "used": 500, "limit": 500}))).unwrap();
        assert!(capped.is_exhausted());
    }
}
