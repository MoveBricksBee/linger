//! 只读本机 Grok CLI 登录态，用来问账户额度。
//!
//! 用 `auth.json` 里当前的 `key`。过期只提示重新 `grok login`，不刷新、不改文件：
//! 刷新会作废正在运行的 CLI 登录。令牌不进日志。

use std::fmt;
use std::path::PathBuf;

use serde_json::Value;

pub(crate) struct GrokAuth {
    pub token: String,
    pub email: Option<String>,
}

impl fmt::Debug for GrokAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrokAuth")
            .field("token", &"<redacted>")
            .field("email", &self.email)
            .finish()
    }
}

const MISSING: &str = "请运行 grok login 后再查用量";
const EXPIRED: &str = "Grok 登录已过期，请运行 grok login";

pub(crate) fn load(now_ms: i64) -> Result<GrokAuth, String> {
    let path = auth_path().ok_or_else(|| MISSING.to_string())?;
    let text = std::fs::read_to_string(path).map_err(|_| MISSING.to_string())?;
    let value: Value = serde_json::from_str(&text).map_err(|_| MISSING.to_string())?;
    load_from_value(&value, now_ms)
}

pub(crate) fn load_from_value(value: &Value, now_ms: i64) -> Result<GrokAuth, String> {
    let obj = value.as_object().ok_or_else(|| MISSING.to_string())?;
    let mut saw_key = false;
    for entry in obj.values() {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let Some(key) = entry
            .get("key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        saw_key = true;
        let email = entry
            .get("email")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let auth = GrokAuth {
            token: key.to_string(),
            email,
        };
        match entry.get("expires_at").and_then(Value::as_str) {
            Some(exp) => match parse_rfc3339_ms(exp) {
                Some(ms) if ms <= now_ms => {}
                _ => return Ok(auth),
            },
            None => return Ok(auth),
        }
    }
    if saw_key {
        Err(EXPIRED.to_string())
    } else {
        Err(MISSING.to_string())
    }
}

fn auth_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".grok").join("auth.json"))
}

/// RFC3339 → Unix 毫秒。小数只取前三位，不四舍五入。解析不了则 `None`。
pub(crate) fn parse_rfc3339_ms(input: &str) -> Option<i64> {
    let b = input.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let year = parse_i32(&b[0..4])?;
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    let month = parse_u32(&b[5..7])?;
    let day = parse_u32(&b[8..10])?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let max_day = *days_in_month.get(month.checked_sub(1)? as usize)?;
    if !(1..=max_day).contains(&day) {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let hour = parse_u32(&b[11..13])?;
    let min = parse_u32(&b[14..16])?;
    let sec = parse_u32(&b[17..19])?;
    if hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut i = 19;
    let mut millis: i64 = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &b[start..i];
        let mut ms = [b'0', b'0', b'0'];
        let n = digits.len().min(3);
        ms[..n].copy_from_slice(&digits[..n]);
        millis = parse_i32(&ms)? as i64;
    }
    if i >= b.len() {
        return None;
    }
    let offset_min: i64 = if b[i] == b'Z' || b[i] == b'z' {
        if i + 1 != b.len() {
            return None;
        }
        0
    } else if b[i] == b'+' || b[i] == b'-' {
        let sign = if b[i] == b'+' { 1 } else { -1 };
        if i + 6 != b.len() || b[i + 3] != b':' {
            return None;
        }
        let oh = parse_u32(&b[i + 1..i + 3])?;
        let om = parse_u32(&b[i + 4..i + 6])?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh as i64 * 60 + om as i64)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day)?;
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour as i64 * 3_600)?
        .checked_add(min as i64 * 60)?
        .checked_add(sec as i64)?
        .checked_sub(offset_min.checked_mul(60)?)?;
    seconds.checked_mul(1_000)?.checked_add(millis)
}

fn days_from_civil(mut y: i32, m: u32, d: u32) -> Option<i64> {
    if m <= 2 {
        y = y.checked_sub(1)?;
    }
    let era = if y >= 0 {
        y / 400
    } else {
        y.checked_sub(399)? / 400
    };
    let yoe = (y - era * 400) as u32;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era as i64) * 146_097 + doe as i64 - 719_468)
}

fn parse_i32(bytes: &[u8]) -> Option<i32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn parse_u32(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_sample_and_epoch() {
        assert_eq!(
            parse_rfc3339_ms("2026-09-29T07:05:16.885Z"),
            Some(1_790_665_516_885)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-09-29T07:05:16.885110800Z"),
            Some(1_790_665_516_885)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-09-29T07:05:16.8859Z"),
            Some(1_790_665_516_885)
        );
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("2026-09-29T15:05:16.885+08:00"),
            Some(1_790_665_516_885)
        );
        assert_eq!(
            parse_rfc3339_ms("2026-09-29T07:05:16.885+00:00"),
            Some(1_790_665_516_885)
        );
        assert_eq!(parse_rfc3339_ms("not-a-date"), None);
    }

    #[test]
    fn prefers_a_live_key_and_skips_empty() {
        let now = 1_790_665_516_885_i64;
        let value = serde_json::json!({
            "a": {"key": "dead-token", "expires_at": "1970-01-01T00:00:00Z", "email": "old@x"},
            "b": {"key": "live-token", "expires_at": "2099-01-01T00:00:00Z", "email": "new@x"},
            "c": {"key": ""}
        });
        let auth = load_from_value(&value, now).unwrap();
        assert_eq!(auth.token, "live-token");
        assert_eq!(auth.email.as_deref(), Some("new@x"));
    }

    #[test]
    fn every_key_expired_does_not_return_the_token() {
        let value = serde_json::json!({
            "a": {"key": "dead-token", "expires_at": "2026-09-29T07:05:16.885110800Z"}
        });
        let err = load_from_value(&value, 1_790_665_516_885).unwrap_err();
        assert!(err.contains("已过期"));
        assert!(!err.contains("dead-token"));
    }

    #[test]
    fn missing_or_unparseable_expiry_is_still_usable() {
        let missing = serde_json::json!({"a": {"key": "plain", "email": "a@b.c"}});
        let auth = load_from_value(&missing, 1).unwrap();
        assert_eq!(auth.token, "plain");
        let bad = serde_json::json!({"a": {"key": "plain", "expires_at": "tomorrow"}});
        assert_eq!(load_from_value(&bad, i64::MAX).unwrap().token, "plain");
    }

    #[test]
    fn no_key_asks_for_login() {
        let err = load_from_value(&serde_json::json!({"a": {"email": "x"}}), 1).unwrap_err();
        assert!(err.contains("grok login"));
        assert!(!err.contains("已过期"));
    }

    #[test]
    fn debug_redacts_the_token() {
        let auth = GrokAuth {
            token: "secret-token-value".into(),
            email: Some("a@b.c".into()),
        };
        let text = format!("{auth:?}");
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("secret-token-value"));
        assert!(text.contains("a@b.c"));
    }
}
