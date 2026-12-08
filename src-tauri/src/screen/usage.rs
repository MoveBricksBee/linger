//! 用量读取。
//!
//! 整条甄别链只问一个问题：**从上一次看到现在，用量涨了没有**。所以这里要的不是
//! 一份完整的账单，是一个**单调递增、单次请求就会动**的标量，外加足够回答
//! 「是哪个模型动的」的明细。
//!
//! 选 `cursor.com/api/usage`，理由与 `refund::auth` 拿它当凭证探针时写的三条一样：
//! GET 只读、不消耗配额、不像卡密登录那样顶号。区别是这条链**高频**调它——
//! 一轮甄别 25 个会话，每个会话稳定窗口内还要轮询几次——所以「不消耗配额」
//! 从顺带的好处变成了硬要求，换接口时必须重新确认。
//!
//! **界面上那个「19% used」用不得**：整数百分比动一次要几十上百次请求，
//! 拿它当判据的结果是永远判「没涨」、永远全部放行，而且不报错。

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::refund::auth::{encode_component, CursorAuth};
use crate::refund::http::{HttpRequest, HttpTransport};

/// 读用量的地址。与凭证探针同一个，见模块头。
pub const USAGE_URL: &str = "https://cursor.com/api/usage";

/// 分桶里代表「用了多少」的那个字段。
///
/// `/api/usage` 按模型分桶，每桶形如 `{"numRequests": 12, "numTokens": 3456, …}`。
/// 取请求数而不是 token 数：请求数每次调用 +1，是这份数据里粒度最细、也最直观的一个。
const COUNTER_KEY: &str = "numRequests";

const TIMEOUT: Duration = Duration::from_secs(20);

/// 一次采样。
///
/// `total` 是判据，`buckets` 是证据——两个会话之间到底哪个模型动了，只有明细说得清，
/// 而那正是这类误判唯一查得下去的线索。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageSample {
    pub total: i64,
    pub buckets: BTreeMap<String, i64>,
}

impl UsageSample {
    /// 明细里跟上一次比动了的那几项，拼成一行给日志用。
    ///
    /// 只列变化的：整份明细十几个模型，每轮都打一遍会把日志环冲垮，而没变的那些
    /// 本来就不承载任何信息。
    pub fn diff_line(&self, previous: &UsageSample) -> String {
        let mut moved: Vec<String> = Vec::new();
        for (key, value) in &self.buckets {
            let before = previous.buckets.get(key).copied().unwrap_or(0);
            if *value != before {
                moved.push(format!("{key} {before}→{value}"));
            }
        }
        // 桶整个消失了也是变化。不记的话，「总数降了但看不出哪儿降的」会变成悬案。
        for key in previous.buckets.keys() {
            if !self.buckets.contains_key(key) {
                moved.push(format!("{key} {}→(消失)", previous.buckets[key]));
            }
        }
        if moved.is_empty() {
            "无分项变化".to_string()
        } else {
            moved.join("，")
        }
    }
}

/// 读一次用量。抽成 trait 只为一件事：让整条甄别链离线可测。
pub trait UsageReader: Send + Sync {
    fn read(&self, auth: &CursorAuth) -> Result<UsageSample, String>;
}

/// 真实现。传输仍然是注入的，所以它自己也能离线测。
pub struct CursorUsageReader {
    transport: std::sync::Arc<dyn HttpTransport>,
}

impl CursorUsageReader {
    pub fn new(transport: std::sync::Arc<dyn HttpTransport>) -> Self {
        Self { transport }
    }
}

impl UsageReader for CursorUsageReader {
    fn read(&self, auth: &CursorAuth) -> Result<UsageSample, String> {
        let url = format!("{USAGE_URL}?user={}", encode_component(&auth.user_id));
        let response = self.transport.send(HttpRequest::get(url, TIMEOUT).header(
            "Cookie",
            format!(
                "WorkosCursorSessionToken={}",
                encode_component(&auth.session_token)
            ),
        ));

        // 网络错误的原文里会带上完整 URL，而 URL 里有 `?user=<userId>`。
        // 这条链的日志是要显示在面板上的，所以出错也得先过一遍掩码。
        if let Some(err) = response.transport_error {
            return Err(format!("用量接口没问通：{}", scrub(&err)));
        }
        if response.status == 401 || response.status == 403 {
            return Err(format!("登录凭证已失效（HTTP {}）", response.status));
        }
        if !response.is_success() {
            return Err(format!("用量接口返回 HTTP {}", response.status));
        }
        let Some(json) = response.json.as_ref() else {
            // 2xx 但不是 JSON，通常是被中间层挡了一层登录页。当成没问出来，
            // 而不是当成「用量为 0」——后者会让整批会话被误判成干净的。
            return Err("用量接口返回的不是 JSON".to_string());
        };
        parse_sample(json).ok_or_else(|| "用量接口的响应里找不到可比的计数".to_string())
    }
}

/// 从响应里合出标量与明细。
///
/// **对全部 key 求和**，中途冒出的新 key 照样计入——那意味着一个新模型被用了，
/// 本来就该算涨。非对象字段（`startOfMonth` 之类）跳过。
///
/// 一个桶都认不出来时返回 `None`：那说明接口换了形状，得让调用方按「没问出来」
/// 处理。返回 `Some(0)` 会被读成「用量为 0」，进而把整批会话放行。
pub fn parse_sample(json: &Value) -> Option<UsageSample> {
    let object = json.as_object()?;
    let mut buckets = BTreeMap::new();
    for (key, value) in object {
        let Some(bucket) = value.as_object() else {
            continue;
        };
        let Some(count) = bucket.get(COUNTER_KEY).and_then(as_int) else {
            continue;
        };
        buckets.insert(key.clone(), count);
    }
    if buckets.is_empty() {
        return None;
    }
    Some(UsageSample {
        total: buckets.values().sum(),
        buckets,
    })
}

fn as_int(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
}

/// 把文本里的 `user=<id>` 掩掉。
///
/// 面板日志会原样显示这些串，而 userId 是账号标识。退款链为「快照里不许出现明文」
/// 专门写了一条单测，这条链沿用同一条纪律。
pub fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("user=") {
        out.push_str(&rest[..at + "user=".len()]);
        rest = &rest[at + "user=".len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '%'))
            .unwrap_or(rest.len());
        if end > 0 {
            out.push_str("<已掩码>");
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;

    use super::*;

    /// 按调用顺序吐预置采样的假读取器。用 `Err` 表示「这一次没问出来」。
    pub struct ScriptedUsage {
        queued: Mutex<Vec<Result<UsageSample, String>>>,
        pub calls: Mutex<usize>,
    }

    impl ScriptedUsage {
        pub fn new(samples: Vec<Result<UsageSample, String>>) -> Self {
            let mut queued = samples;
            queued.reverse();
            Self {
                queued: Mutex::new(queued),
                calls: Mutex::new(0),
            }
        }

        /// 只关心总数时的便捷构造。
        pub fn totals(totals: Vec<i64>) -> Self {
            Self::new(totals.into_iter().map(|t| Ok(sample(t))).collect())
        }

        pub fn call_count(&self) -> usize {
            *self.calls.lock().unwrap()
        }
    }

    impl UsageReader for ScriptedUsage {
        fn read(&self, _auth: &CursorAuth) -> Result<UsageSample, String> {
            *self.calls.lock().unwrap() += 1;
            // 脚本用完就一直吐最后一个：稳定窗口的轮询次数由退避曲线决定，
            // 让每条测试都精确数出请求次数只会把测试写死在实现细节上。
            let mut queued = self.queued.lock().unwrap();
            if queued.len() > 1 {
                queued.pop().expect("len > 1")
            } else {
                queued
                    .last()
                    .cloned()
                    .unwrap_or_else(|| Err("脚本空了".to_string()))
            }
        }
    }

    pub fn sample(total: i64) -> UsageSample {
        UsageSample {
            total,
            buckets: BTreeMap::from([("auto".to_string(), total)]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refund::auth::parse_manual_auth;
    use crate::refund::http::testing::FakeTransport;
    use crate::refund::http::HttpResponse;
    use serde_json::json;

    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJnb29nbGUtb2F1dGgyfHVzZXJfMDFBQkMiLCJlbWFpbCI6ImFAYi5jb20iLCJleHAiOjIwMDAwMDAwMDB9.sig";

    fn auth() -> CursorAuth {
        parse_manual_auth(JWT).expect("测试用的 JWT 解得开")
    }

    fn read_with(
        response: HttpResponse,
    ) -> (Result<UsageSample, String>, std::sync::Arc<FakeTransport>) {
        let transport = std::sync::Arc::new(FakeTransport::new(vec![response]));
        let reader = CursorUsageReader::new(transport.clone());
        let result = reader.read(&auth());
        (result, transport)
    }

    #[test]
    fn the_scalar_is_the_sum_over_every_model_bucket() {
        let json = json!({
            "gpt-4": { "numRequests": 10, "numTokens": 999 },
            "gpt-4o": { "numRequests": 3 },
            "startOfMonth": "2026-08-01",
        });
        let sample = parse_sample(&json).expect("认得出两个桶");
        assert_eq!(sample.total, 13);
        assert_eq!(sample.buckets.len(), 2, "非对象字段不该被当成桶");
        assert_eq!(sample.buckets["gpt-4"], 10);
    }

    #[test]
    fn an_unrecognisable_shape_is_an_error_not_a_zero() {
        // 这一条是这个模块最重要的断言。接口换了形状时若回 Some(0)，
        // 上层会读成「用量为 0」→ 整批会话当成干净的放行，而且不报错。
        assert!(parse_sample(&json!({ "startOfMonth": "2026-08-01" })).is_none());
        assert!(parse_sample(&json!({ "gpt-4": { "numTokens": 5 } })).is_none());
        assert!(parse_sample(&json!([1, 2, 3])).is_none());
    }

    #[test]
    fn a_new_bucket_appearing_mid_run_counts_as_growth() {
        let before = parse_sample(&json!({ "gpt-4": { "numRequests": 10 } })).unwrap();
        let after = parse_sample(&json!({
            "gpt-4": { "numRequests": 10 },
            "claude": { "numRequests": 1 },
        }))
        .unwrap();
        assert!(after.total > before.total, "新模型被用了就是涨了");
        assert!(after.diff_line(&before).contains("claude 0→1"));
    }

    #[test]
    fn the_diff_line_lists_only_what_moved_including_vanished_buckets() {
        let before = parse_sample(&json!({
            "a": { "numRequests": 1 },
            "b": { "numRequests": 2 },
        }))
        .unwrap();
        let after = parse_sample(&json!({ "a": { "numRequests": 4 } })).unwrap();
        let line = after.diff_line(&before);
        assert!(line.contains("a 1→4"));
        assert!(
            line.contains("b 2→(消失)"),
            "桶消失了也得记，否则降了查不出哪儿降的"
        );

        assert_eq!(after.diff_line(&after), "无分项变化");
    }

    #[test]
    fn the_request_carries_the_encoded_session_cookie() {
        let (result, transport) = read_with(HttpResponse::ok(200, r#"{"auto":{"numRequests":2}}"#));
        assert_eq!(result.unwrap().total, 2);

        let request = &transport.requests()[0];
        assert!(request.url.contains("cursor.com/api/usage"));
        let cookie = &request.headers["Cookie"];
        assert!(cookie.starts_with("WorkosCursorSessionToken="));
        // `::` 必须编码，否则 Cookie 头会被切坏。
        assert!(cookie.contains("%3A%3A"), "cookie 没编码：{cookie}");
    }

    #[test]
    fn a_dead_credential_and_a_non_json_body_are_both_errors() {
        let (result, _) = read_with(HttpResponse::ok(401, r#"{"error":"nope"}"#));
        assert!(result.unwrap_err().contains("凭证已失效"));

        // 2xx 但不是 JSON（多半是被挡了一层登录页）当成没问出来。
        // 当成 0 的话整批会话会被误判成干净的。
        let (result, _) = read_with(HttpResponse::ok(200, "<html>login</html>"));
        assert!(result.unwrap_err().contains("不是 JSON"));

        let (result, _) = read_with(HttpResponse::failed("连接超时"));
        assert!(result.unwrap_err().contains("没问通"));
    }

    #[test]
    fn the_user_id_never_survives_into_a_log_line() {
        // 网络错误的原文带完整 URL，而 URL 里有 ?user=<userId>。面板日志会原样显示。
        let raw = "error sending request for url (https://cursor.com/api/usage?user=user_01ABCDEF): timed out";
        let scrubbed = scrub(raw);
        assert!(!scrubbed.contains("user_01ABCDEF"), "{scrubbed}");
        assert!(scrubbed.contains("user=<已掩码>"));
        assert!(scrubbed.contains("timed out"), "掩码不该把别的内容也吃掉");

        // 没有 user= 的文本原样返回，别把正常日志改花了。
        assert_eq!(scrub("plain message"), "plain message");
        // 结尾正好是 `user=` 时不能 panic，也没什么可掩的。
        assert_eq!(scrub("trailing user="), "trailing user=");
    }
}
