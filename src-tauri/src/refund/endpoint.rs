//! 主线处理的调用壳：一次 POST，地址与请求体都由用户在面板上填。
//!
//! 这里原先是两条写死的线路（奥仔 / 痕心），各带一套协议——奥仔要「卡密换令牌 →
//! 提交 → 轮询任务 → 查余额」四步，痕心是卡密直接作 Bearer 一次同步返回。
//! 面板改成「填地址 + 填参数」之后那个分叉没法留了：自由地址猜不出对面是哪一套。
//! 保下来的是痕心那一套，因为它是两者里能用一次通用 POST 表达的那个；
//! 于是原来填痕心的人换过来照旧能用，填奥仔的人得换一个同步接口。
//!
//! **响应解析是宽的**：`operation.status` / 顶层 `status`、`userMessage` / `message` /
//! `detail`、`card.remainingUses` / `remainingUses` / `remaining` 都认。写死一种键名
//! 等于把「自由填地址」缩回「自由填地址但必须长得跟某一家一样」。
//!
//! 时钟仍然是注入的（[`Clock`]）——它同时被 `crate::screen` 用着，跟着这一层走。

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::http::{pick_num, pick_str, HttpRequest, HttpTransport};

/// 请求体模板里代表 Cursor 登录态的占位符。
pub const TOKEN_PLACEHOLDER: &str = "{{token}}";
/// 请求体模板里代表卡密的占位符。卡密默认走 `Authorization` 头，
/// 但有的接口要它在 body 里，所以这一位也留着。
pub const CARD_PLACEHOLDER: &str = "{{card}}";

/// 没填过参数时给的那份。键名照痕心的来——面板上第一眼看到的应该是个能跑的例子，
/// 不是一个空框。
pub const DEFAULT_REQUEST_BODY: &str = "{\"token\": \"{{token}}\"}";

/// 一次提交的超时。原先两条线路都用 120 秒，同步接口这边照旧。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// 时钟与睡眠。注入进来是为了让等待与倒计时离线可测。
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn sleep(&self, duration: Duration);
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or_default()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// 一次提交的结果。
#[derive(Debug, Clone, Default)]
pub struct ProcessResult {
    pub ok: bool,
    pub http_status: u16,
    /// `succeeded` / `failed` / `uncertain` / `invalid`，直接透传服务端的值。
    pub status: Option<String>,
    pub user_message: Option<String>,
    pub remaining_uses: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub raw: Option<String>,
}

pub struct ProcessOptions<'a> {
    /// 用户填的完整地址。
    pub service_url: String,
    /// 用户填的请求体，占位符还没换。
    pub request_body: String,
    pub card_code: String,
    pub session_token: String,
    pub idempotency_key: String,
    pub on_progress: &'a dyn Fn(&str),
}

/// 地址填得对不对。返回 `Err` 就别发——**这一步必须在发之前**，
/// 因为发出去的东西是用户的 Cursor 登录态，发错地方没有撤回。
pub fn validate_url(raw: &str) -> Result<(), String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("退款 API 地址是空的。".into());
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| format!("地址得以 https:// 或 http:// 开头，现在是「{url}」。"))?;
    if rest.trim().is_empty() {
        return Err(format!("地址只有协议头，没有主机名：「{url}」。"));
    }
    Ok(())
}

/// 把模板里的占位符换成真值，并确认换完还是一份合法 JSON。
///
/// 值走 `serde_json` 转义再去掉外层引号，所以凭证里真出现引号或反斜杠也不会
/// 把模板撑破。**先替换再解析**，而不是解析成 `Value` 再改字段：用户可能把占位符
/// 放在任何位置（嵌套对象、数组、甚至拼在字符串中间），按字段改就限死了形状。
pub fn render_body(template: &str, session_token: &str, card_code: &str) -> Result<String, String> {
    let body = template
        .replace(TOKEN_PLACEHOLDER, &escape_json_fragment(session_token))
        .replace(CARD_PLACEHOLDER, &escape_json_fragment(card_code));
    match serde_json::from_str::<Value>(&body) {
        Ok(_) => Ok(body),
        // 报错里**不带 body 原文**：占位符已经换成真凭证了，打出去就等于把它写进日志。
        Err(err) => Err(format!("参数不是合法 JSON（{err}），本次没有发出去。")),
    }
}

/// 转义成能直接嵌进 JSON 字符串字面量里的片段（不含外层引号）。
fn escape_json_fragment(raw: &str) -> String {
    let quoted = Value::String(raw.to_string()).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

pub struct EndpointClient {
    transport: Arc<dyn HttpTransport>,
    #[allow(dead_code)]
    clock: Arc<dyn Clock>,
}

impl EndpointClient {
    pub fn new(transport: Arc<dyn HttpTransport>, clock: Arc<dyn Clock>) -> Self {
        Self { transport, clock }
    }

    /// 凭证探针与提交共用同一个传输，不另建一份。
    pub fn transport(&self) -> &dyn HttpTransport {
        self.transport.as_ref()
    }

    pub fn process(&self, options: &ProcessOptions<'_>) -> ProcessResult {
        if let Err(message) = validate_url(&options.service_url) {
            return ProcessResult {
                error_message: Some(message),
                ..Default::default()
            };
        }
        let body = match render_body(
            &options.request_body,
            &options.session_token,
            &options.card_code,
        ) {
            Ok(body) => body,
            Err(message) => {
                return ProcessResult {
                    error_message: Some(message),
                    ..Default::default()
                }
            }
        };

        (options.on_progress)("正在提交处理请求…");
        let response = self.transport.send(
            HttpRequest::post_json(options.service_url.trim(), body, REQUEST_TIMEOUT)
                .header("Authorization", format!("Bearer {}", options.card_code))
                .header("Idempotency-Key", &options.idempotency_key),
        );
        if let Some(err) = response.transport_error {
            return ProcessResult {
                error_message: Some(err),
                ..Default::default()
            };
        }

        let root = response.json.as_ref();
        let operation = root.and_then(|v| v.get("operation"));
        let card = root.and_then(|v| v.get("card"));
        let error = root.and_then(|v| v.get("error"));
        // 顶层 `ok: false` 是显式失败；没这个键就只看 HTTP 码。
        let ok_flag = root.and_then(|v| v.get("ok")) != Some(&Value::Bool(false));

        ProcessResult {
            ok: ok_flag && response.is_success(),
            http_status: response.status,
            status: pick_str(operation, "status").or_else(|| response.pick_str("status")),
            user_message: pick_str(operation, "userMessage")
                .or_else(|| response.pick_str("userMessage"))
                .or_else(|| response.pick_str("message"))
                .or_else(|| response.pick_str("detail")),
            remaining_uses: pick_num(card, "remainingUses")
                .or_else(|| response.pick_num("remainingUses"))
                .or_else(|| response.pick_num("remaining")),
            error_code: pick_str(error, "code").or_else(|| response.pick_str("code")),
            error_message: pick_str(error, "message"),
            raw: Some(response.text),
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    /// 虚拟时钟：`sleep` 只是把指针往前拨，于是倒计时在单测里瞬间跑完。
    pub struct FakeClock {
        now: AtomicI64,
    }

    impl FakeClock {
        pub fn new(start_ms: i64) -> Self {
            Self {
                now: AtomicI64::new(start_ms),
            }
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }

        fn sleep(&self, duration: Duration) {
            self.now
                .fetch_add(duration.as_millis() as i64, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::http::testing::FakeTransport;
    use super::super::http::HttpResponse;
    use super::testing::FakeClock;
    use super::*;

    fn noop(_: &str) {}

    fn make_client(responses: Vec<HttpResponse>) -> (EndpointClient, Arc<FakeTransport>) {
        let transport = Arc::new(FakeTransport::new(responses));
        let client = EndpointClient::new(
            transport.clone(),
            Arc::new(FakeClock::new(1_700_000_000_000)),
        );
        (client, transport)
    }

    fn options<'a>(on_progress: &'a dyn Fn(&str)) -> ProcessOptions<'a> {
        ProcessOptions {
            service_url: "https://example.test/api/v1/process".into(),
            request_body: DEFAULT_REQUEST_BODY.into(),
            card_code: "CARD-1".into(),
            session_token: "user_01::jwt".into(),
            idempotency_key: "idem-1".into(),
            on_progress,
        }
    }

    #[test]
    fn it_posts_the_rendered_body_with_the_card_as_bearer() {
        let (client, transport) = make_client(vec![HttpResponse::ok(
            200,
            r#"{"ok":true,"operation":{"status":"succeeded","userMessage":"已处理"},"card":{"remainingUses":4}}"#,
        )]);
        let result = client.process(&options(&noop));

        assert!(result.ok);
        assert_eq!(result.status.as_deref(), Some("succeeded"));
        assert_eq!(result.user_message.as_deref(), Some("已处理"));
        assert_eq!(result.remaining_uses, Some(4));

        let request = &transport.requests()[0];
        assert_eq!(request.url, "https://example.test/api/v1/process");
        assert_eq!(request.headers["Authorization"], "Bearer CARD-1");
        assert_eq!(request.headers["Idempotency-Key"], "idem-1");
        assert_eq!(
            request.body.as_deref(),
            Some(r#"{"token": "user_01::jwt"}"#)
        );
    }

    /// 键名不写死：换个接口用顶层 `message` / `remaining`，面板照样有话显示。
    /// 写死一种就等于把「自由填地址」缩回「地址自由但形状必须一样」。
    #[test]
    fn the_flat_shape_is_understood_too() {
        let (client, _) = make_client(vec![HttpResponse::ok(
            200,
            r#"{"status":"succeeded","message":"ok 了","remaining":9}"#,
        )]);
        let result = client.process(&options(&noop));
        assert!(result.ok);
        assert_eq!(result.user_message.as_deref(), Some("ok 了"));
        assert_eq!(result.remaining_uses, Some(9));
    }

    #[test]
    fn a_non_2xx_or_an_explicit_ok_false_is_a_failure() {
        let (client, _) = make_client(vec![HttpResponse::ok(500, r#"{"detail":"炸了"}"#)]);
        let result = client.process(&options(&noop));
        assert!(!result.ok);
        assert_eq!(result.http_status, 500);
        assert_eq!(result.user_message.as_deref(), Some("炸了"));

        // HTTP 200 但 `ok:false`——两条判据缺一不可。
        let (client, _) = make_client(vec![HttpResponse::ok(
            200,
            r#"{"ok":false,"error":{"code":"CARD_EXHAUSTED","message":"次数用完了"}}"#,
        )]);
        let result = client.process(&options(&noop));
        assert!(!result.ok);
        assert_eq!(result.error_code.as_deref(), Some("CARD_EXHAUSTED"));
        assert_eq!(result.error_message.as_deref(), Some("次数用完了"));
    }

    /// 地址不合法就**一个字节都不发**。发出去的是 Cursor 登录态，发错地方没有撤回。
    #[test]
    fn a_bad_url_never_reaches_the_transport() {
        for bad in [
            "",
            "   ",
            "example.test/api",
            "ftp://example.test",
            "https://",
        ] {
            let (client, transport) = make_client(vec![]);
            let result = client.process(&ProcessOptions {
                service_url: bad.into(),
                ..options(&noop)
            });
            assert!(!result.ok, "「{bad}」不该被放行");
            assert!(result.error_message.is_some());
            assert_eq!(transport.requests().len(), 0, "「{bad}」把请求发出去了");
        }
        assert!(validate_url("https://example.test/x").is_ok());
        assert!(validate_url(" http://127.0.0.1:8080/x ").is_ok());
    }

    /// 参数不是合法 JSON 也不发：让它撞服务端只会换回一句看不懂的 400。
    #[test]
    fn a_body_that_stops_being_json_after_substitution_is_caught_locally() {
        let (client, transport) = make_client(vec![]);
        let result = client.process(&ProcessOptions {
            request_body: "{\"token\": {{token}}}".into(), // 占位符没加引号
            ..options(&noop)
        });
        assert!(!result.ok);
        assert_eq!(transport.requests().len(), 0);
        let message = result.error_message.unwrap();
        assert!(message.contains("合法 JSON"), "{message}");
        // 报错不能把换进去的凭证再打一遍。
        assert!(!message.contains("user_01::jwt"), "{message}");
    }

    /// 凭证里真带引号或反斜杠时，模板不能被撑破。
    #[test]
    fn substituted_values_are_json_escaped() {
        let body = render_body(
            r#"{"token": "{{token}}", "card": "{{card}}"}"#,
            r#"a"b\c"#,
            "CARD-1",
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["token"], Value::String(r#"a"b\c"#.into()));
        assert_eq!(parsed["card"], Value::String("CARD-1".into()));
    }

    /// 出厂那份参数得是能直接跑的——面板第一眼看到的应该是个例子，不是空框。
    #[test]
    fn the_factory_request_body_is_valid_json_and_carries_the_token() {
        assert!(DEFAULT_REQUEST_BODY.contains(TOKEN_PLACEHOLDER));
        let rendered = render_body(DEFAULT_REQUEST_BODY, "user_01::jwt", "CARD-1").unwrap();
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["token"], Value::String("user_01::jwt".into()));
    }
}
