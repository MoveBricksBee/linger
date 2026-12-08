//! Cursor 登录凭证：解析、本地体检、联网核对。
//!
//! 凭证只有「用户自己填」这一个来源——与扩展一致，也与计划文档 §6 第 1 条约束一致：
//! 不去翻 Cursor 自己的登录态。一旦从本机自动取，性质就从「用户自己决定交出凭证」
//! 变成「软件替他交」。

use std::fmt;
use std::time::Duration;

use serde_json::Value;

use super::http::{HttpRequest, HttpTransport};

/// 凭证探针地址。选 Cursor 官网的用量查询，是因为它同时满足三个条件：
/// GET 只读、不消耗任何配额、不像卡密登录那样会把别处的会话顶下线，
/// 而且会话失效时明确回 401，正好当判据。
pub const DEFAULT_SESSION_PROBE_URL: &str = "https://cursor.com/api/usage";

/// 把机密收成「前 8 位…后 4 位」。太短就整串打码——短到看得出全貌时，
/// 打码只剩形式意义，不如干脆什么都不露。
pub fn mask_secret(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 16 {
        return "*".repeat(chars.len().min(8));
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// 解析好的凭证。
///
/// **手写 `Debug` 打掩码，不 `derive`**：derive 出来的那份迟早会被某处 `{:?}` 打进日志，
/// 而这里装的是账号的完整登录态。这一条与 `credentials.json` 里的卡密同理。
#[derive(Clone, PartialEq, Eq)]
pub struct CursorAuth {
    pub user_id: String,
    pub jwt: String,
    /// 接口要的 `USER_ID::JWT`。
    pub session_token: String,
    pub email: Option<String>,
    /// JWT 自称的到期时刻，Unix 秒。
    pub exp: Option<i64>,
}

impl fmt::Debug for CursorAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CursorAuth")
            .field("user_id", &self.user_id)
            .field("jwt", &mask_secret(&self.jwt))
            .field("email", &self.email)
            .field("exp", &self.exp)
            .finish()
    }
}

/// `decodeURIComponent` 的等价物。解不动返回 `None`，由调用方决定是回退还是报错。
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            // 不完整的转义（`%A` 结尾、`%ZZ`）在 JS 里是抛 URIError，这里返回 None，
            // 调用方照旧用原串——凭证里本来就可能有孤零零一个百分号。
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// base64url 解码。手写而不是引 base64 crate：只用在 JWT 载荷这一处，
/// 且解不开也不该拦着用户（服务端才是最终判官），值不上一个新依赖。
fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    fn sextet(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        })
    }

    let cleaned: Vec<u8> = input.bytes().filter(|b| *b != b'=').collect();
    if cleaned.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    for chunk in cleaned.chunks(4) {
        let mut acc = 0u32;
        for byte in chunk {
            acc = (acc << 6) | sextet(*byte)?;
        }
        // 末尾不足 4 个字符时左移补齐，再按实际字节数取。
        acc <<= 6 * (4 - chunk.len());
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..1 + chunk.len() - 1]);
    }
    Some(out)
}

fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let (_header, payload) = (parts.next()?, parts.next()?);
    if parts.next().is_none() || parts.next().is_some() {
        return None;
    }
    serde_json::from_slice(&base64url_decode(payload)?).ok()
}

/// 从 `sub`（形如 `google-oauth2|user_01...`）取出接口用的用户 ID。
fn user_id_from_sub(sub: Option<&str>) -> String {
    let sub = sub.unwrap_or_default();
    match sub.rfind('|') {
        Some(pipe) => sub[pipe + 1..].to_string(),
        None => sub.to_string(),
    }
}

/// 把用户填的那串解析成 [`CursorAuth`]。
///
/// 两种写法都收：完整的 `USER_ID::JWT`，或者光一段 JWT（`USER_ID` 从 `sub` 里补）。
///
/// 先解百分号再拆分隔符：凭证常从 Cookie 或 URL 里复制出来，其中的 `::` 会变成 `%3A%3A`，
/// 不解码就会把 `USER_ID` 当成 JWT 头的一部分发给服务端。
pub fn parse_manual_auth(raw: &str) -> Option<CursorAuth> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let text = percent_decode(trimmed).unwrap_or_else(|| trimmed.to_string());

    let (explicit, jwt) = match text.find("::") {
        Some(sep) => (text[..sep].trim(), text[sep + 2..].trim()),
        None => ("", text.trim()),
    };
    if jwt.split('.').count() != 3 {
        return None;
    }

    let payload = decode_jwt_payload(jwt);
    let payload_str = |key: &str| {
        payload
            .as_ref()
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    // 显式写了 USER_ID 就认它——JWT 解不开也不该拦着用户。
    let user_id = if explicit.is_empty() {
        user_id_from_sub(payload_str("sub").as_deref())
    } else {
        explicit.to_string()
    };
    if user_id.is_empty() {
        return None;
    }

    Some(CursorAuth {
        session_token: format!("{user_id}::{jwt}"),
        user_id,
        jwt: jwt.to_string(),
        email: payload_str("email"),
        exp: payload
            .as_ref()
            .and_then(|p| p.get("exp"))
            .and_then(Value::as_i64),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// 还没填。
    Missing,
    /// 格式对，但 JWT 自称已过期。
    Expired,
    /// 格式对，联网核对通过。
    Valid,
    /// 服务端明确说这个会话不认。
    Invalid,
    /// 没问出来（没联网核对，或探针本身失败）。按可用继续。
    Unknown,
}

impl Verdict {
    /// 「坏」的两档。`Unknown` 不在其中——探针没问出来不该当成凭证有问题。
    pub fn is_bad(self) -> bool {
        matches!(self, Verdict::Missing | Verdict::Expired | Verdict::Invalid)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Missing => "missing",
            Verdict::Expired => "expired",
            Verdict::Valid => "valid",
            Verdict::Invalid => "invalid",
            Verdict::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TokenCheck {
    pub verdict: Verdict,
    pub message: String,
    pub email: Option<String>,
    pub user_id: Option<String>,
    /// JWT 自称的到期时刻，毫秒。
    pub expires_at_ms: Option<i64>,
    pub http_status: Option<u16>,
    pub checked_at_ms: i64,
}

impl TokenCheck {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "verdict": self.verdict.as_str(),
            "message": self.message,
            "email": self.email,
            "userId": self.user_id,
            "expiresAtMs": self.expires_at_ms,
            "httpStatus": self.http_status,
            "checkedAtMs": self.checked_at_ms,
        })
    }
}

fn expiry_text(expires_at_ms: Option<i64>, now_ms: i64) -> String {
    match expires_at_ms {
        Some(at) => {
            let days = (at - now_ms) as f64 / 86_400_000.0;
            format!("，本地有效期还剩 {} 天", days.round() as i64)
        }
        None => String::new(),
    }
}

/// 只看本地能看出来的部分：有没有、格式对不对、JWT 自称过期没有。
pub fn inspect_cursor_auth(auth: Option<&CursorAuth>, now_ms: i64) -> TokenCheck {
    let Some(auth) = auth.filter(|a| !a.user_id.is_empty() && !a.jwt.is_empty()) else {
        return TokenCheck {
            verdict: Verdict::Missing,
            message: "还没填登录凭证，在第 1 步粘贴一串 USER_ID::JWT 再试。".into(),
            email: None,
            user_id: None,
            expires_at_ms: None,
            http_status: None,
            checked_at_ms: now_ms,
        };
    };

    let expires_at_ms = auth.exp.map(|exp| exp * 1000);
    let base = TokenCheck {
        verdict: Verdict::Unknown,
        message: "凭证格式正常，尚未联网核对。".into(),
        email: auth.email.clone(),
        user_id: Some(auth.user_id.clone()),
        expires_at_ms,
        http_status: None,
        checked_at_ms: now_ms,
    };
    match expires_at_ms {
        Some(at) if at <= now_ms => TokenCheck {
            verdict: Verdict::Expired,
            message: "这串凭证已经过期，换一串新的。".into(),
            ..base
        },
        _ => base,
    }
}

#[derive(Debug, Clone)]
pub struct Probe {
    pub verdict: Verdict,
    pub http_status: u16,
    pub detail: Option<String>,
}

/// 联网核对凭证是不是还活着。
///
/// 这一步不能省：JWT 里的 `exp` 是 60 天后，可会话在服务端随时会被顶掉——
/// 那种情况下本地怎么看都是「没过期」，只有问一次才知道。探针不扣次数、不改任何状态。
pub fn probe_cursor_session(
    transport: &dyn HttpTransport,
    probe_url: Option<&str>,
    auth: &CursorAuth,
    timeout: Duration,
) -> Probe {
    let base = probe_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(DEFAULT_SESSION_PROBE_URL);
    let joiner = if base.contains('?') { '&' } else { '?' };
    let url = format!("{base}{joiner}user={}", encode_component(&auth.user_id));

    let response = transport.send(HttpRequest::get(url, timeout).header(
        "Cookie",
        format!(
            "WorkosCursorSessionToken={}",
            encode_component(&auth.session_token)
        ),
    ));

    if let Some(err) = response.transport_error {
        return Probe {
            verdict: Verdict::Unknown,
            http_status: 0,
            detail: Some(err),
        };
    }
    if response.status == 401 || response.status == 403 {
        return Probe {
            verdict: Verdict::Invalid,
            http_status: response.status,
            detail: response
                .pick_str("description")
                .or_else(|| response.pick_str("error")),
        };
    }
    // 空响应体也算没问出来：认证探针拿不到内容时，2xx 本身说明不了会话还在。
    if response.is_success() && !response.text.trim().is_empty() {
        return Probe {
            verdict: Verdict::Valid,
            http_status: response.status,
            detail: None,
        };
    }
    let detail = response.text.trim().chars().take(200).collect::<String>();
    Probe {
        verdict: Verdict::Unknown,
        http_status: response.status,
        detail: Some(if detail.is_empty() {
            format!("接口返回 HTTP {}", response.status)
        } else {
            detail
        }),
    }
}

/// `encodeURIComponent` 的等价物。
pub fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 本地体检 + 联网核对，合成面板要显示的那一条结论。
///
/// 本地就已经能定性（没有 / 已过期）时不必再问；`local_only` 则是用户自己关掉了联网核对。
pub fn check_cursor_token(
    transport: &dyn HttpTransport,
    auth: Option<&CursorAuth>,
    probe_url: Option<&str>,
    local_only: bool,
    timeout: Duration,
    now_ms: i64,
) -> TokenCheck {
    let local = inspect_cursor_auth(auth, now_ms);
    let Some(auth) = auth else { return local };
    if local.verdict != Verdict::Unknown || local_only {
        return local;
    }

    let probe = probe_cursor_session(transport, probe_url, auth, timeout);
    let who = local
        .email
        .as_deref()
        .map(|e| format!("（{e}）"))
        .unwrap_or_default();

    match probe.verdict {
        Verdict::Valid => TokenCheck {
            verdict: Verdict::Valid,
            message: format!(
                "凭证有效{who}{}。",
                expiry_text(local.expires_at_ms, now_ms)
            ),
            http_status: Some(probe.http_status),
            ..local
        },
        Verdict::Invalid => TokenCheck {
            verdict: Verdict::Invalid,
            message: format!(
                "这个登录状态已失效{who}：服务端回 HTTP {}{}。token 没到期不代表还能用，重新登录一次拿一串新的凭证。",
                probe.http_status,
                probe
                    .detail
                    .as_deref()
                    .map(|d| format!("（{d}）"))
                    .unwrap_or_default()
            ),
            http_status: Some(probe.http_status),
            ..local
        },
        _ => TokenCheck {
            verdict: Verdict::Unknown,
            message: format!(
                "凭证没核对成功{who}：{}。已按可用继续。",
                probe.detail.as_deref().unwrap_or("探针没有返回结果")
            ),
            http_status: (probe.http_status != 0).then_some(probe.http_status),
            ..local
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::http::testing::FakeTransport;
    use super::super::http::HttpResponse;
    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(15);

    /// `{"sub":"google-oauth2|user_01ABC","email":"a@b.com","exp":2000000000}`
    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJnb29nbGUtb2F1dGgyfHVzZXJfMDFBQkMiLCJlbWFpbCI6ImFAYi5jb20iLCJleHAiOjIwMDAwMDAwMDB9.sig";

    #[test]
    fn percent_encoded_separator_is_decoded_before_the_split() {
        // 从 Cookie 复制出来的凭证里 `::` 是 `%3A%3A`。不先解码就会把 user_01ABC
        // 当成 JWT 头的一部分，整串发出去服务端必然不认，而报错还看不出是这个原因。
        let auth = parse_manual_auth(&format!("user_01ABC%3A%3A{JWT}")).unwrap();
        assert_eq!(auth.user_id, "user_01ABC");
        assert_eq!(auth.jwt, JWT);
        assert_eq!(auth.session_token, format!("user_01ABC::{JWT}"));
    }

    #[test]
    fn user_id_falls_back_to_the_sub_claim_and_strips_the_provider_prefix() {
        // 只贴一段 JWT 也收：USER_ID 从 sub 里补，取最后一个 `|` 之后那截。
        let auth = parse_manual_auth(JWT).unwrap();
        assert_eq!(auth.user_id, "user_01ABC");
        assert_eq!(auth.email.as_deref(), Some("a@b.com"));
        assert_eq!(auth.exp, Some(2_000_000_000));
    }

    #[test]
    fn an_explicit_user_id_wins_even_when_the_jwt_cannot_be_decoded() {
        // 服务端才是最终判官：JWT 解不开不该拦着用户提交。
        let auth = parse_manual_auth("user_09XYZ::not.base64.here").unwrap();
        assert_eq!(auth.user_id, "user_09XYZ");
        assert_eq!(auth.email, None);
        assert_eq!(auth.exp, None);

        // 但三段式都凑不齐的，连提交的价值都没有。
        assert!(parse_manual_auth("user_09XYZ::whatever").is_none());
        assert!(parse_manual_auth("   ").is_none());
        // 没有显式 ID、JWT 里也没有 sub → 无从构造 session_token。
        assert!(parse_manual_auth("eyJhbGciOiJIUzI1NiJ9.e30.sig").is_none());
    }

    #[test]
    fn a_stray_percent_sign_does_not_break_an_otherwise_usable_credential() {
        // 不完整的百分号转义在 JS 里是抛 URIError，扩展捕获后照用原串。
        let auth = parse_manual_auth(&format!("user_01%ABC::{JWT}")).unwrap();
        assert_eq!(auth.user_id, "user_01%ABC");
    }

    #[test]
    fn masking_never_leaks_the_whole_secret() {
        let secret = "abcdefghijklmnopqrstuvwxyz";
        let masked = mask_secret(secret);
        assert_eq!(masked, "abcdefgh…wxyz");
        assert!(!masked.contains("ijklmnopqrst"));
        // 短到看得出全貌时干脆全打码，别露出「其实就这么长」这个信息。
        assert_eq!(mask_secret("short"), "*****");
        assert_eq!(mask_secret("sixteen-chars-16"), "********");
        assert_eq!(mask_secret(""), "");

        // Debug 也不能漏——这一条才是这个函数存在的真正理由。
        let auth = parse_manual_auth(JWT).unwrap();
        let printed = format!("{auth:?}");
        assert!(
            !printed.contains(JWT),
            "Debug 把完整 JWT 打出来了：{printed}"
        );
        assert!(printed.contains("user_01ABC"));
    }

    #[test]
    fn local_inspection_catches_missing_and_self_declared_expiry_without_network() {
        let now = 2_000_000_000_000i64;
        assert_eq!(inspect_cursor_auth(None, now).verdict, Verdict::Missing);

        let auth = parse_manual_auth(JWT).unwrap();
        // exp = 2000000000 秒 = 2000000000000 毫秒，正好等于 now → 已过期。
        assert_eq!(
            inspect_cursor_auth(Some(&auth), now).verdict,
            Verdict::Expired
        );
        // 提前一天看就还没过期，但也还没联网核对。
        let earlier = inspect_cursor_auth(Some(&auth), now - 86_400_000);
        assert_eq!(earlier.verdict, Verdict::Unknown);
        assert_eq!(earlier.email.as_deref(), Some("a@b.com"));
    }

    #[test]
    fn an_empty_2xx_body_is_not_treated_as_a_valid_session() {
        // 认证探针拿不到内容时，2xx 本身说明不了会话还在——这一条照抄扩展，
        // 判成 valid 会让一串死凭证一路走到提交，白扣一次卡密。
        let auth = parse_manual_auth(JWT).unwrap();
        let transport = FakeTransport::new(vec![HttpResponse::ok(200, "   ")]);
        assert_eq!(
            probe_cursor_session(&transport, None, &auth, TIMEOUT).verdict,
            Verdict::Unknown
        );

        let transport = FakeTransport::new(vec![HttpResponse::ok(200, r#"{"usage":1}"#)]);
        assert_eq!(
            probe_cursor_session(&transport, None, &auth, TIMEOUT).verdict,
            Verdict::Valid
        );
    }

    #[test]
    fn the_probe_sends_the_session_cookie_url_encoded() {
        let auth = parse_manual_auth(JWT).unwrap();
        let transport = FakeTransport::new(vec![HttpResponse::ok(200, "{}")]);
        probe_cursor_session(&transport, None, &auth, TIMEOUT);

        let request = &transport.requests()[0];
        assert!(request.url.starts_with(DEFAULT_SESSION_PROBE_URL));
        assert!(request.url.contains("user=user_01ABC"));
        let cookie = &request.headers["Cookie"];
        assert!(cookie.starts_with("WorkosCursorSessionToken="));
        // `::` 必须编码，否则 Cookie 头会被切坏。
        assert!(cookie.contains("%3A%3A"), "cookie 没编码：{cookie}");
    }

    #[test]
    fn a_transport_failure_stays_unknown_so_a_flaky_network_never_blocks_the_user() {
        let auth = parse_manual_auth(JWT).unwrap();
        let transport = FakeTransport::new(vec![HttpResponse::failed("连接超时")]);
        let check = check_cursor_token(&transport, Some(&auth), None, false, TIMEOUT, 0);
        assert_eq!(check.verdict, Verdict::Unknown);
        assert!(!check.verdict.is_bad(), "没问出来不该算凭证有问题");
        assert!(check.message.contains("已按可用继续"));
    }

    #[test]
    fn a_401_from_the_probe_is_a_definite_invalid_verdict() {
        let auth = parse_manual_auth(JWT).unwrap();
        let transport = FakeTransport::new(vec![HttpResponse::ok(
            401,
            r#"{"error":"not_authenticated"}"#,
        )]);
        let check = check_cursor_token(&transport, Some(&auth), None, false, TIMEOUT, 0);
        assert_eq!(check.verdict, Verdict::Invalid);
        assert!(check.verdict.is_bad());
        assert!(check.message.contains("not_authenticated"));
        assert_eq!(check.http_status, Some(401));
    }

    #[test]
    fn local_only_and_locally_decided_verdicts_never_touch_the_network() {
        let auth = parse_manual_auth(JWT).unwrap();
        // local_only：用户自己关掉了联网核对。
        let transport = FakeTransport::new(vec![]);
        let check = check_cursor_token(&transport, Some(&auth), None, true, TIMEOUT, 0);
        assert_eq!(check.verdict, Verdict::Unknown);
        assert!(transport.requests().is_empty());

        // 本地已经能定性成 expired，再问一次也是白问。
        let transport = FakeTransport::new(vec![]);
        let check = check_cursor_token(
            &transport,
            Some(&auth),
            None,
            false,
            TIMEOUT,
            2_000_000_000_000,
        );
        assert_eq!(check.verdict, Verdict::Expired);
        assert!(transport.requests().is_empty());
    }
}
