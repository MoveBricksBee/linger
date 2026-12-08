//! 退款链共用的 HTTP 层。
//!
//! 统一约定照抄扩展 `dist/src/http.js`：**网络错误不抛，包进 `transport_error` 一起返回**。
//! 调用方要把它当成「没问出结果」而不是「结果是失败」——这两者在扣不扣次数、拦不拦人上
//! 完全不同：探针问不通就拦人，会让网络抖一下的用户整批发不出去。
//!
//! 传输被抽成 [`HttpTransport`]，真实现走 reqwest，测试注入假件。于是令牌缓存、401 重试、
//! 轮询循环、结果映射全部离线可断言，一次网络都不用发。

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// 一次请求。`headers` 用 BTreeMap 而不是 HashMap，是为了让测试里的断言有稳定顺序。
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    /// `None` = 不带请求体（GET）。
    pub body: Option<String>,
    pub timeout: Duration,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            timeout,
        }
    }

    pub fn post_json(url: impl Into<String>, body: impl Into<String>, timeout: Duration) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: BTreeMap::new(),
            body: Some(body.into()),
            timeout,
        }
    }

    pub fn header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(key.into(), value.into());
        self
    }
}

/// 一次响应。`status == 0` 且 `transport_error` 有值 = 根本没问到服务端。
#[derive(Debug, Clone, Default)]
pub struct HttpResponse {
    pub status: u16,
    pub text: String,
    pub json: Option<Value>,
    pub transport_error: Option<String>,
}

impl HttpResponse {
    pub fn ok(status: u16, text: impl Into<String>) -> Self {
        let text = text.into();
        let json = serde_json::from_str(&text).ok();
        Self {
            status,
            text,
            json,
            transport_error: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            status: 0,
            text: String::new(),
            json: None,
            transport_error: Some(message.into()),
        }
    }

    pub fn is_success(&self) -> bool {
        self.transport_error.is_none() && (200..300).contains(&self.status)
    }

    /// 从 JSON 里取一个非空字符串，取不到返回 `None`。对齐扩展的 `pickString`：
    /// 接口时不时会回 `""` 或 `null`，那和「没这个字段」是一回事。
    pub fn pick_str(&self, key: &str) -> Option<String> {
        pick_str(self.json.as_ref(), key)
    }

    pub fn pick_num(&self, key: &str) -> Option<i64> {
        pick_num(self.json.as_ref(), key)
    }
}

pub fn pick_str(value: Option<&Value>, key: &str) -> Option<String> {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn pick_num(value: Option<&Value>, key: &str) -> Option<i64> {
    let raw = value.and_then(|v| v.get(key))?;
    raw.as_i64()
        .or_else(|| raw.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
}

pub trait HttpTransport: Send + Sync {
    fn send(&self, request: HttpRequest) -> HttpResponse;
}

/// Shared client: a fresh schannel handshake through the local SOCKS proxy
/// often dies with unexpected EOF. Reusing the pool avoids that, and the
/// handshake itself is retried a few times before the caller sees an error.
/// TLS floor is 1.2 (schannel otherwise offers SSL3/1.0/1.1 and the peer
/// resets). HTTP/1 keeps the connection reusable without h2 renegotiation.
pub struct ReqwestTransport;

fn shared_client() -> reqwest::blocking::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .http1_only()
                .connect_timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(90))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) LingerQuota/0.3")
                .build()
                .expect("linger http client")
        })
        .clone()
}

fn error_chain(err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut src = err.source();
    let mut hops = 0;
    while let Some(inner) = src {
        if hops >= 4 {
            break;
        }
        parts.push(inner.to_string());
        src = inner.source();
        hops += 1;
    }
    parts.join(" | ")
}

fn handshake_flake(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("eof")
        || lower.contains("handshake")
        || lower.contains("sending request")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
        || lower.contains("incomplete message")
}

fn dispatch(
    client: &reqwest::blocking::Client,
    request: &HttpRequest,
) -> Result<HttpResponse, String> {
    let mut builder = match request.method {
        Method::Get => client.get(&request.url),
        Method::Post => client.post(&request.url),
    };
    builder = builder
        .timeout(request.timeout)
        .header("Accept", "application/json");
    if request.body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    for (key, value) in &request.headers {
        builder = builder.header(key.as_str(), value.as_str());
    }
    if let Some(body) = request.body.clone() {
        builder = builder.body(body);
    }
    match builder.send() {
        Ok(response) => {
            let status = response.status().as_u16();
            match response.text() {
                Ok(text) => Ok(HttpResponse::ok(status, text)),
                Err(err) => Ok(HttpResponse::failed(format!(
                    "{} {} read body failed (HTTP {status}): {err}",
                    request.method.as_str(),
                    request.url
                ))),
            }
        }
        Err(err) if err.is_timeout() => Err(format!(
            "request timeout ({}s)",
            request.timeout.as_secs().max(1)
        )),
        Err(err) => Err(error_chain(&err)),
    }
}

impl HttpTransport for ReqwestTransport {
    fn send(&self, request: HttpRequest) -> HttpResponse {
        let client = shared_client();
        let mut last = String::new();
        for attempt in 0..5 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(200 * attempt as u64));
            }
            match dispatch(&client, &request) {
                Ok(response) => return response,
                Err(err) if attempt < 4 && handshake_flake(&err) => last = err,
                Err(err) => return HttpResponse::failed(err),
            }
        }
        HttpResponse::failed(last)
    }
}

// 这里原先有 `origin_of` / `parse_origin`：把线路地址收敛成 origin，好往上拼
// 「换令牌」「查余额」那几条子路径。地址改成自由填之后一次提交就是一整个 URL，
// 没有第二条路径要拼，它们就没有调用者了。

#[cfg(test)]
pub(crate) mod testing {
    use std::sync::Mutex;

    use super::*;

    /// 按调用顺序吐预置响应的假传输，并记下每一次请求好让测试断言发了什么。
    /// 响应用完之后再调就是 panic——那说明被测代码多发了一次请求，是要抓的 bug 不是噪音。
    pub struct FakeTransport {
        queued: Mutex<Vec<HttpResponse>>,
        pub seen: Mutex<Vec<HttpRequest>>,
    }

    impl FakeTransport {
        pub fn new(responses: Vec<HttpResponse>) -> Self {
            let mut queued = responses;
            queued.reverse();
            Self {
                queued: Mutex::new(queued),
                seen: Mutex::new(Vec::new()),
            }
        }

        pub fn requests(&self) -> Vec<HttpRequest> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl HttpTransport for FakeTransport {
        fn send(&self, request: HttpRequest) -> HttpResponse {
            self.seen.lock().unwrap().push(request.clone());
            self.queued
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| panic!("假传输没有为 {} 预置响应", request.url))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_helpers_treat_empty_and_wrong_type_as_absent() {
        let response = HttpResponse::ok(
            200,
            r#"{"a":"x","blank":"","nil":null,"n":7,"f":7.9,"nan":"7"}"#,
        );
        assert_eq!(response.pick_str("a").as_deref(), Some("x"));
        // 空串与 null 都当成没这个字段——接口两种都回过。
        assert_eq!(response.pick_str("blank"), None);
        assert_eq!(response.pick_str("nil"), None);
        assert_eq!(response.pick_str("missing"), None);
        assert_eq!(response.pick_num("n"), Some(7));
        assert_eq!(response.pick_num("f"), Some(7));
        // 数字写成字符串不认：宽松取值是为了容忍缺字段，不是为了猜类型。
        assert_eq!(response.pick_num("nan"), None);
        assert_eq!(response.pick_num("a"), None);
    }

    #[test]
    fn non_json_body_still_yields_a_response_with_the_raw_text() {
        // 服务端挂了会回一整页 HTML。解析不出 JSON 不能让整条链炸，
        // 原文要留着——日志里那一行「返回 HTTP 502：<html>…」就是靠它。
        let response = HttpResponse::ok(502, "<html>bad gateway</html>");
        assert!(response.json.is_none());
        assert_eq!(response.text, "<html>bad gateway</html>");
        assert!(!response.is_success());
        assert!(response.transport_error.is_none());
    }

    #[test]
    fn transport_failure_is_not_a_zero_status_success() {
        let response = HttpResponse::failed("连接被拒绝");
        assert_eq!(response.status, 0);
        assert!(!response.is_success());
        assert_eq!(response.transport_error.as_deref(), Some("连接被拒绝"));
    }
}
