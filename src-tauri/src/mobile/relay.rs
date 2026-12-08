//! 远程中继的桌面侧（`relay/linger-relay.mjs` 的对端）。
//!
//! 桌面**主动出站**：一条线程对中继 `GET /_relay/pull` 长轮询，拉到的手机请求逐条交给
//! 与本地 TCP 完全相同的 [`dispatch`]；普通答复 `POST /_relay/respond` 回去，
//! `/api/events` 则 `POST /_relay/stream` 后用 [`RelaySink`] 把 SSE 帧经 `POST /_relay/frames`
//! 泵过去。桌面不开任何公网入口，中继不看 token、不落数据。
//!
//! 超时与失败语义（计划 §4.5 的表）：pull 读超时 35s（> 中继 25s 长轮询窗口），其余调用 10s；
//! `frames` 收到 410 = 手机已断 → 立即收尾；其它错误隔 1s 重试一次，再失败视同 410；
//! pull 失败按 1s → 2s → … → 30s 退避。
//!
//! reqwest 的阻塞客户端只在这里的工人线程上建和用，绝不碰 tauri 的异步线程。

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[cfg(test)]
use super::RelaySnapshot;
use super::{
    dispatch, run_sse_session, Dispatch, FrameSink, MobileHost, MobileState, Request, Transport,
};

const PULL_TIMEOUT: Duration = Duration::from_secs(35);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_RANGE_BYTES: usize = 256 * 1024;
const BODY_TRANSFER_TIMEOUT: Duration = Duration::from_secs(115);
const FRAMES_RETRY_PAUSE: Duration = Duration::from_secs(1);
const MAX_BACKOFF_SECS: u64 = 30;
const KICKED_STATUS: &str = "这个账号已在另一台电脑登录";

enum PullError {
    /// 网络、密钥失效、中继 5xx：退避后重试。
    Retry(String),
    /// 同一账号的另一台桌面登录了。停线程，不再重连。
    Kicked,
}

fn is_kicked_body(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    value.get("kicked").and_then(Value::as_bool) == Some(true)
        || value.get("error").and_then(Value::as_str) == Some("kicked")
}

/// 默认公网中继。自建中继使用独立的账号保险库。
pub const PUBLIC_RELAY_URL: &str = match option_env!("LINGER_PUBLIC_RELAY_URL") {
    Some(origin) => origin,
    None => "https://relay.example.invalid",
};
pub fn normalize_origin(value:&str)->Result<String,String>{
    let value=value.trim();if value.is_empty(){return Ok(PUBLIC_RELAY_URL.into());}
    if value.chars().any(char::is_control){return Err("中继地址包含无效字符".into());}
    let url=reqwest::Url::parse(value).map_err(|_|"中继地址无效")?;
    let local=url.host_str().is_some_and(|host|host=="localhost"||host.trim_matches(['[',']']).parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback()));
    if (url.scheme()!="https"&&!(url.scheme()=="http"&&local)) || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() || url.path()!="/" {return Err("使用 HTTPS 中继源地址，不含账号、路径、查询参数或片段；HTTP 仅用于本机调试".into());}
    Ok(url.origin().ascii_serialization())
}

/// 出站配置。手机同步开着且账号会话非空才出站；地址由调用方传入。
/// 设置页这条路径固定传 [`PUBLIC_RELAY_URL`]。`secret` 字段装着账号会话。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayConfig {
    pub url: String,
    /// 账号会话。字段名沿用旧的 Bearer 槽，pull 不再发送中继密钥。
    pub secret: String,
}

impl RelayConfig {
    pub fn from_settings(enabled: bool, url: &str, session: &str) -> Option<RelayConfig> {
        let url = url.trim().trim_end_matches('/');
        let session = session.trim();
        (enabled && !url.is_empty() && !session.is_empty()).then(|| RelayConfig {
            url: url.to_string(),
            secret: session.to_string(),
        })
    }

    /// 手机打开的中继根地址。远程二维码不再夹带桌面 token。
    pub fn app_url(&self) -> String {
        self.url.clone()
    }

    fn endpoint(&self, name: &str) -> String {
        format!("{}/_relay/{name}", self.url)
    }
}

/// 一条 pull 线程的句柄。`stop()` 置停止位，线程在当前长轮询返回后退出；
/// 正在泵的 SSE 会话不受影响——它们随手机断开或主开关关闭（客户端表被清空）自行收尾。
pub(crate) struct RelayHandle {
    stop: Arc<AtomicBool>,
    config: RelayConfig,
}

impl RelayHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn config(&self) -> &RelayConfig {
        &self.config
    }
}

/// 起 pull 线程。`generation` 是 [`MobileState`] 发的代际号：线程只回写与自己同代的状态，
/// 旧线程晚退出时不会把新配置的「在线」改成「离线」。
pub(crate) fn start(
    state: MobileState,
    host: Arc<dyn MobileHost>,
    config: RelayConfig,
    generation: u64,
) -> RelayHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = RelayHandle {
        stop: Arc::clone(&stop),
        config: config.clone(),
    };
    if let Err(e) = thread::Builder::new()
        .name("linger-relay-pull".into())
        .spawn(move || pull_loop(state, host, config, generation, stop))
    {
        eprintln!("[relay] spawn pull thread failed: {e}");
    }
    handle
}

// ---------------------------------------------------------------------------
// 中继 HTTP 面
// ---------------------------------------------------------------------------

struct RelayApi {
    client: reqwest::blocking::Client,
    config: RelayConfig,
}

struct Pulled {
    id: String,
    request: Request,
    body_bytes: Option<usize>,
}

impl RelayApi {
    fn pull(&self) -> Result<Vec<Pulled>, PullError> {
        let response = self
            .client
            .get(self.config.endpoint("pull"))
            .query(&[("bodyRanges", "1")])
            .bearer_auth(&self.config.secret)
            .timeout(PULL_TIMEOUT)
            .send()
            .map_err(|e| PullError::Retry(format!("pull: {e}")))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .map_err(|e| PullError::Retry(format!("pull: {e}")))?;
        if is_kicked_body(&text) {
            return Err(PullError::Kicked);
        }
        if status == 401 {
            return Err(PullError::Retry(
                "pull: HTTP 401（登录已失效，请重新登录）".into(),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(PullError::Retry(format!("pull: HTTP {status}")));
        }
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| PullError::Retry(format!("pull: bad json: {e}")))?;
        Ok(parse_pulled(&body))
    }

    /// Read the original bytes on the request worker. A broken range can be
    /// resumed at the last byte received without repeating application dispatch.
    fn download_body(&self, id: &str, size: usize) -> Result<String, String> {
        let deadline = Instant::now() + BODY_TRANSFER_TIMEOUT;
        let mut bytes = Vec::new();
        let mut stalled = 0;
        while bytes.len() < size {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("body transfer timed out".into()); }
            let start = bytes.len();
            let end = (start + BODY_RANGE_BYTES).min(size) - 1;
            let length = (end - start + 1) as u64;
            let response = self.client.get(self.config.endpoint("body"))
                .bearer_auth(&self.config.secret)
                .query(&[("id", id)])
                .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .timeout(remaining.min(Duration::from_secs(25)))
                .send();
            match response {
                Ok(response) if response.status() == reqwest::StatusCode::PARTIAL_CONTENT => {
                    let range = format!("bytes {start}-{end}/{size}");
                    if response.headers().get(reqwest::header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok()) != Some(range.as_str())
                        || response.content_length().is_some_and(|len| len != length) {
                        return Err("invalid body range response".into());
                    }
                    // read_to_end keeps the prefix even when the connection is reset.
                    let _ = response.take(length).read_to_end(&mut bytes);
                }
                Ok(response) if !response.status().is_server_error() => {
                    return Err(format!("body range HTTP {}", response.status().as_u16()));
                }
                _ => {}
            }
            if bytes.len() == start {
                stalled += 1;
                if stalled >= 3 { return Err("body transfer stalled".into()); }
                thread::sleep(Duration::from_millis(250 * stalled));
            } else {
                stalled = 0;
            }
        }
        String::from_utf8(bytes).map_err(|_| "invalid request body encoding".into())
    }

    /// 便宜的鉴权探针：拿一个不存在的 id 去 `respond`。
    /// 404 = 连得上且会话有效，401 = 登录失效，body 里的 kicked = 换过电脑，停掉不再重试。
    fn probe(&self) -> Result<(), PullError> {
        match self.post_text("respond", &json!({ "id": "probe", "status": 0 })) {
            Ok((status, body)) if is_kicked_body(&body) => {
                let _ = status;
                Err(PullError::Kicked)
            }
            Ok((404, _)) | Ok((200, _)) => Ok(()),
            Ok((401, _)) => Err(PullError::Retry(
                "HTTP 401（登录已失效，请重新登录）".into(),
            )),
            Ok((code, _)) => Err(PullError::Retry(format!("probe: HTTP {code}"))),
            Err(e) => Err(PullError::Retry(format!("probe: {e}"))),
        }
    }

    /// 返回 HTTP 状态码；传输层失败给 Err。
    fn post(&self, name: &str, payload: &Value) -> Result<u16, String> {
        self.post_text(name, payload).map(|(status, _)| status)
    }

    fn post_text(&self, name: &str, payload: &Value) -> Result<(u16, String), String> {
        let response = self
            .client
            .post(self.config.endpoint(name))
            .bearer_auth(&self.config.secret)
            .json(payload)
            .timeout(CALL_TIMEOUT)
            .send()
            .map_err(|e| format!("{name}: {e}"))?;
        let status = response.status().as_u16();
        let text = response.text().unwrap_or_default();
        Ok((status, text))
    }
}

/// 把 `{requests:[{id,method,path,query,body}]}` 拆成本地 [`Request`]；形状不对的条目跳过。
fn parse_pulled(body: &Value) -> Vec<Pulled> {
    body.get("requests")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id")?.as_str()?.to_string();
                    let body_bytes = match item.get("bodyBytes") {
                        None => None, // Inline body from a small request or an older relay.
                        Some(value) => {
                            let size = usize::try_from(value.as_u64()?).ok()?;
                            if !(1..=super::MAX_REPLY_BODY_BYTES).contains(&size) || item.get("body").is_some() {
                                return None;
                            }
                            Some(size)
                        }
                    };
                    let str_of = |key: &str| {
                        item.get(key)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    };
                    Some(Pulled {
                        id,
                        body_bytes,
                        request: Request {
                            method: str_of("method"),
                            path: str_of("path"),
                            query: str_of("query"),
                            body: str_of("body"),
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// pull 循环与逐请求处理
// ---------------------------------------------------------------------------

fn pull_loop(
    state: MobileState,
    host: Arc<dyn MobileHost>,
    config: RelayConfig,
    generation: u64,
    stop: Arc<AtomicBool>,
) {
    // 与额度客户端同一下限：schannel 默认含 SSL3/TLS 1.0/1.1 时，严格站点会 unexpected EOF。
    let client = match reqwest::blocking::Client::builder()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            state.set_relay_status(generation, false, Some(format!("http client: {e}")));
            return;
        }
    };
    let api = Arc::new(RelayApi { client, config });
    eprintln!("[relay] connecting to {}", api.config.url);

    let mut failures: u32 = 0;
    let mut was_online = false;
    let mut terminal: Option<String> = None;
    while !stop.load(Ordering::SeqCst) {
        if !was_online {
            // 离线状态下先探针再长轮询：在线与否、会话是否还有效，一秒内就有答案。
            match api.probe() {
                Ok(()) => {}
                Err(PullError::Kicked) => {
                    eprintln!("[relay] {KICKED_STATUS}");
                    terminal = Some(KICKED_STATUS.into());
                    break;
                }
                Err(PullError::Retry(e)) => {
                    failures += 1;
                    if failures == 1 {
                        eprintln!("[relay] offline: {e}");
                    }
                    state.set_relay_status(generation, false, Some(e));
                    sleep_interruptible(backoff_delay(failures), &stop);
                    continue;
                }
            }
            eprintln!("[relay] online ({})", api.config.url);
            was_online = true;
            failures = 0;
            state.set_relay_status(generation, true, None);
        }
        match api.pull() {
            Ok(requests) => {
                failures = 0;
                state.set_relay_status(generation, true, None);
                for pulled in requests {
                    let state = state.clone();
                    let host = Arc::clone(&host);
                    let api = Arc::clone(&api);
                    let _ = thread::Builder::new()
                        .name("linger-relay-req".into())
                        .spawn(move || handle_relayed(state, host, api, pulled, generation));
                }
            }
            Err(PullError::Kicked) => {
                eprintln!("[relay] {KICKED_STATUS}");
                terminal = Some(KICKED_STATUS.into());
                break;
            }
            Err(PullError::Retry(e)) => {
                failures += 1;
                eprintln!("[relay] offline: {e}");
                was_online = false;
                state.set_relay_status(generation, false, Some(e));
                sleep_interruptible(backoff_delay(failures), &stop);
            }
        }
    }
    state.set_relay_status(generation, false, terminal);
    eprintln!("[relay] stopped ({})", api.config.url);
}

/// 一条手机请求的完整生命周期：分发 → 答复；SSE 则开流、泵帧、收尾。
fn handle_relayed(
    state: MobileState,
    host: Arc<dyn MobileHost>,
    api: Arc<RelayApi>,
    mut pulled: Pulled,
    generation: u64,
) {
    if let Some(size) = pulled.body_bytes {
        match api.download_body(&pulled.id, size) {
            Ok(body) => pulled.request.body = body,
            Err(error) => {
                eprintln!("[relay] body transfer {}: {error}", pulled.id);
                let payload = respond_payload(&pulled.id, 502, "application/json",
                    br#"{"ok":false,"error":"relay body transfer interrupted"}"#);
                let _ = api.post("respond", &payload);
                return;
            }
        }
    }
    let mut channel=None;
    if pulled.request.path=="/api/secure" && pulled.request.method=="POST" {
        let opened=serde_json::from_str::<Value>(&pulled.request.body).map_err(|_|"secure_invalid_json".into()).and_then(|value|state.open_secure(&value));
        match opened {Ok((secure,request))=>{channel=Some(secure);pulled.request=request;},Err(_)=>{let _=api.post("respond",&respond_payload(&pulled.id,403,"application/json",b"{\"error\":\"secure_channel_rejected\"}"));return;}}
    }
    let dispatch=if channel.is_some(){super::dispatch_secure(&state,&host,&pulled.request,generation)}else{super::dispatch_relay(&state,&host,&pulled.request,generation)};
    match dispatch {
        Dispatch::Response(response) => {
            let payload = if let Some(channel)=channel.as_ref(){
                match channel.seal("response",&json!({"status":response.status,"contentType":response.content_type,"bodyB64":base64_encode(&response.body)})){
                    Ok(sealed)=>respond_payload(&pulled.id,200,"application/json",&serde_json::to_vec(&sealed).unwrap_or_default()),Err(_)=>return,
                }
            }else{respond_payload(
                &pulled.id,
                response.status,
                response.content_type,
                &response.body,
            )};
            match api.post("respond", &payload) {
                Ok(200) => {}
                // 410 = 手机没等到答复就走了；404 = 中继那边已经 504 过了。都不值得重试。
                Ok(code) => eprintln!("[relay] respond {} -> HTTP {code}", pulled.id),
                Err(e) => eprintln!("[relay] {e}"),
            }
        }
        Dispatch::Sse { client_id, view, epoch } => {
            match api.post("stream", &json!({ "id": pulled.id })) {
                Ok(200) => {}
                Ok(code) => {
                    eprintln!("[relay] stream {} refused: HTTP {code}", pulled.id);
                    return;
                }
                Err(e) => {
                    eprintln!("[relay] {e}");
                    return;
                }
            }
            let mut sink = RelaySink {
                api: Arc::clone(&api),
                id: pulled.id.clone(),
                gone: false,
                channel,
                sequence:0,
            };
            super::run_sse_session_at(&mut sink, &state, &host, &client_id, view, epoch);
            if !sink.gone {
                // 会话因桌面侧原因结束（开关关闭 / 同名重连顶替）：把手机那头的流也关掉，
                // 否则它要等到中继判桌面离线才会断。
                let _ = api.post("end", &json!({ "id": pulled.id }));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SSE 帧出口：POST /_relay/frames
// ---------------------------------------------------------------------------

struct RelaySink {
    api: Arc<RelayApi>,
    id: String,
    /// 手机已断（410）或中继连续两次不可达：两种情况都不再值得发 `end`。
    gone: bool,
    channel:Option<super::secure::Channel>,
    sequence:u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    Delivered,
    Gone,
    Failed(String),
}

impl RelaySink {
    fn push_once(&self, frames: &[String]) -> Delivery {
        match self
            .api
            .post("frames", &json!({ "id": self.id, "frames": frames }))
        {
            Ok(200) => Delivery::Delivered,
            Ok(410) => Delivery::Gone,
            Ok(code) => Delivery::Failed(format!("HTTP {code}")),
            Err(e) => Delivery::Failed(e),
        }
    }
}

impl FrameSink for RelaySink {
    fn send(&mut self, frames: &[String]) -> bool {
        let encrypted;
        let frames=if let Some(channel)=&self.channel{
            self.sequence=self.sequence.saturating_add(1);
            let envelope=match channel.seal("frame",&json!({"sequence":self.sequence,"frames":frames})){Ok(value)=>value,Err(_)=>return false};
            encrypted=vec![format!("event: encrypted\ndata: {}\n\n",serde_json::to_string(&envelope).unwrap_or_default())];&encrypted[..]
        }else{frames};
        let delivered = deliver_with_retry(
            || self.push_once(frames),
            || thread::sleep(FRAMES_RETRY_PAUSE),
        );
        if !delivered {
            self.gone = true;
        }
        delivered
    }
}

/// 帧交付的状态机：送达 → 继续；410 → 手机没了，立即收尾；其它失败 → 隔一拍再试一次，
/// 再失败视同 410（中继都不可达了，会话留着也没意义，手机重连后会重新建流）。
fn deliver_with_retry(mut attempt: impl FnMut() -> Delivery, pause: impl Fn()) -> bool {
    match attempt() {
        Delivery::Delivered => true,
        Delivery::Gone => false,
        Delivery::Failed(first) => {
            pause();
            match attempt() {
                Delivery::Delivered => true,
                Delivery::Gone => false,
                Delivery::Failed(second) => {
                    eprintln!("[relay] frames failed twice: {first}; {second}");
                    false
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 纯函数
// ---------------------------------------------------------------------------

/// `respond` 的载荷：文本直传 `body`，省 33% 体积也省一次解码；只有真二进制（`/icon.png`）
/// 走 `bodyB64`。判据是「能不能当 UTF-8 读」——PNG 的首字节 0x89 就不是合法 UTF-8。
fn respond_payload(id: &str, status: u16, content_type: &str, body: &[u8]) -> Value {
    match std::str::from_utf8(body) {
        Ok(text) => {
            json!({ "id": id, "status": status, "contentType": content_type, "body": text })
        }
        Err(_) => json!({
            "id": id,
            "status": status,
            "contentType": content_type,
            "bodyB64": base64_encode(body),
        }),
    }
}

/// 标准字母表、带 `=` 填充的 base64。只需编码不需解码，二十来行不值得为它加 crate。
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// 第 n 次连续失败后等多久：1s, 2s, 4s, 8s, 16s, 30s, 30s, …
fn backoff_delay(failures: u32) -> Duration {
    let exp = failures.saturating_sub(1).min(5);
    Duration::from_secs((1u64 << exp).min(MAX_BACKOFF_SECS))
}

/// 退避期间也要能被 stop 叫醒：分小段睡。
fn sleep_interruptible(total: Duration, stop: &AtomicBool) {
    let step = Duration::from_millis(200);
    let mut slept = Duration::ZERO;
    while slept < total && !stop.load(Ordering::SeqCst) {
        let nap = step.min(total - slept);
        thread::sleep(nap);
        slept += nap;
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn relay_is_only_configured_when_the_switch_is_on_and_both_keys_are_present() {
        assert!(RelayConfig::from_settings(false, "https://r.example", "s").is_none());
        assert!(RelayConfig::from_settings(true, "", "s").is_none());
        assert!(RelayConfig::from_settings(true, "https://r.example", "  ").is_none());
        let cfg = RelayConfig::from_settings(true, " https://r.example/ ", " s3cret ").unwrap();
        assert_eq!(cfg.url, "https://r.example", "去空白、去尾斜杠");
        assert_eq!(cfg.secret, "s3cret");
        assert_eq!(cfg.endpoint("pull"), "https://r.example/_relay/pull");
        assert_eq!(cfg.app_url(), "https://r.example");
    }

    #[test]
    fn a_kicked_payload_is_terminal_and_a_normal_pull_is_not() {
        assert!(is_kicked_body(r#"{"kicked":true,"requests":[]}"#));
        assert!(is_kicked_body(r#"{"ok":false,"error":"kicked"}"#));
        assert!(!is_kicked_body(r#"{"ok":true,"requests":[]}"#));
        assert!(!is_kicked_body("not json"));
    }

    #[test]
    fn backoff_doubles_from_one_second_and_caps_at_thirty() {
        let secs: Vec<u64> = (1..=8).map(|n| backoff_delay(n).as_secs()).collect();
        assert_eq!(secs, vec![1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff_delay(0).as_secs(), 1);
    }

    #[test]
    fn base64_matches_the_rfc_vectors_and_handles_high_bytes() {
        for (raw, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw.as_bytes()), encoded, "{raw:?}");
        }
        assert_eq!(
            base64_encode(&[0x00, 0xff, 0x89, 0x50, 0x4e, 0x47]),
            "AP+JUE5H"
        );
    }

    #[test]
    fn respond_payload_sends_text_inline_and_only_binary_as_base64() {
        let text = respond_payload("r1", 200, "application/json", br#"{"ok":true}"#);
        assert_eq!(text["id"], "r1");
        assert_eq!(text["status"], 200);
        assert_eq!(text["contentType"], "application/json");
        assert_eq!(text["body"], r#"{"ok":true}"#);
        assert!(text.get("bodyB64").is_none());

        let html = respond_payload("r2", 200, "text/html; charset=utf-8", "汉字".as_bytes());
        assert_eq!(html["body"], "汉字", "UTF-8 文本原样直传，包括多字节");

        let png = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let binary = respond_payload("r3", 200, "image/png", &png);
        assert!(binary.get("body").is_none());
        assert_eq!(binary["bodyB64"], "iVBORw0KGgo=");
    }

    #[test]
    fn interrupted_body_resumes_at_the_received_byte_and_checks_the_range() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let original = "图片说明".repeat(32 * 1024);
        let size = original.len();
        let api = RelayApi {
            client: reqwest::blocking::Client::builder().no_proxy().build().unwrap(),
            config: RelayConfig { url: format!("http://{address}"), secret: "fixture".into() },
        };
        thread::scope(|scope| {
            let source = original.as_bytes();
            scope.spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(8);
                let mut offset = 0;
                loop {
                    let (mut socket, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "expected another range request");
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("accept: {error}"),
                    };
                    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let headers: Vec<_> = BufReader::new(&socket).lines().map(Result::unwrap)
                        .take_while(|line| !line.is_empty()).collect();
                    let invalid = offset == size;
                    let start = if invalid { 0 } else { offset };
                    let end = (start + BODY_RANGE_BYTES).min(size) - 1;
                    let length = end - start + 1;
                    assert!(headers.iter().any(|h| h.eq_ignore_ascii_case(&format!("Range: bytes={start}-{end}"))));
                    let reported_start = if invalid { 1 } else { start };
                    write!(socket, "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {length}\r\nContent-Range: bytes {reported_start}-{end}/{size}\r\n\r\n").unwrap();
                    if invalid { break; }
                    // The first response closes in the middle of a UTF-8 code point.
                    let sent = if start == 0 { 4097 } else { length };
                    socket.write_all(&source[start..start + sent]).unwrap();
                    offset += sent;
                }
            });
            assert!(api.download_body("fixture", size).unwrap() == original);
            assert_eq!(api.download_body("bad-range", size).unwrap_err(), "invalid body range response");
        });
    }

    #[test]
    fn pulled_requests_are_parsed_and_malformed_items_are_skipped() {
        let body = json!({
            "requests": [
                { "id": "a", "method": "POST", "path": "/api/reply", "query": "k=t", "body": "{\"x\":1}" },
                { "method": "GET", "path": "/no-id" },
                { "id": "b", "method": "GET", "path": "/api/state" },
            ]
        });
        let pulled = parse_pulled(&body);
        assert_eq!(pulled.len(), 2);
        assert_eq!(pulled[0].id, "a");
        assert_eq!(pulled[0].request.method, "POST");
        assert_eq!(pulled[0].request.path, "/api/reply");
        assert_eq!(pulled[0].request.query, "k=t");
        assert_eq!(pulled[0].request.body, "{\"x\":1}");
        assert_eq!(pulled[1].id, "b");
        assert_eq!(pulled[1].request.query, "", "缺省字段给空串，不是 panic");
        assert!(parse_pulled(&json!({})).is_empty());
        assert!(parse_pulled(&json!({ "requests": "nope" })).is_empty());
    }

    #[test]
    fn frame_delivery_retries_once_on_transport_errors_but_never_on_410() {
        // 送达：一次就够，不暂停。
        let pauses = Cell::new(0);
        assert!(deliver_with_retry(
            || Delivery::Delivered,
            || pauses.set(pauses.get() + 1)
        ));
        assert_eq!(pauses.get(), 0);

        // 410：立即放弃，不重试也不暂停。
        let attempts = Cell::new(0);
        let ok = deliver_with_retry(
            || {
                attempts.set(attempts.get() + 1);
                Delivery::Gone
            },
            || pauses.set(pauses.get() + 1),
        );
        assert!(!ok);
        assert_eq!(attempts.get(), 1);
        assert_eq!(pauses.get(), 0);

        // 抖动一次后成功：重试一次、暂停一次。
        let attempts = Cell::new(0);
        let ok = deliver_with_retry(
            || {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Delivery::Failed("timeout".into())
                } else {
                    Delivery::Delivered
                }
            },
            || pauses.set(pauses.get() + 1),
        );
        assert!(ok);
        assert_eq!(attempts.get(), 2);
        assert_eq!(pauses.get(), 1);

        // 连续两次失败：视同 410，不再第三次。
        let attempts = Cell::new(0);
        let ok = deliver_with_retry(
            || {
                attempts.set(attempts.get() + 1);
                Delivery::Failed("down".into())
            },
            || {},
        );
        assert!(!ok);
        assert_eq!(attempts.get(), 2);
    }

    // ---- 端到端：真的 node 中继（门控）----

    /// 需要 `node` 在 PATH 且 `LINGER_RELAY_E2E=1`。跑法：
    /// `LINGER_RELAY_E2E=1 cargo test -- --ignored mobile::relay::tests::e2e`
    #[test]
    #[ignore]
    fn e2e_desktop_pulls_from_a_real_relay_and_a_phone_talks_through_it() {
        use crate::mobile::tests::{http, http_raw, next_event, temp_store, DirectHost};
        use crate::wait::WaitState;
        use std::net::TcpListener;
        use std::process::Stdio;

        if std::env::var("LINGER_RELAY_E2E").ok().as_deref() != Some("1") {
            eprintln!("skip: set LINGER_RELAY_E2E=1 to run the relay end-to-end test");
            return;
        }

        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("relay")
            .join("linger-relay.mjs");
        let scratch = std::env::temp_dir().join(format!("linger-relay-e2e-{port}"));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        let inbox = scratch.join("inbox.jsonl");
        let accounts = scratch.join("accounts.json");
        let relay = Child(
            crate::commands::no_window_command("node")
                .arg(&script)
                .env("RELAY_SECRET", "e2e-relay-secret")
                .env("PORT", port.to_string())
                .env("HOST", "127.0.0.1")
                .env("LINGER_EXPOSE_CAPTCHA", "1")
                .env("LINGER_E2E_INBOX", &inbox)
                .env("ACCOUNT_FILE", &accounts)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn node relay"),
        );
        // 等中继监听。
        let mut up = false;
        for _ in 0..50 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                up = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(up, "relay did not start");

        let store = temp_store("relay-e2e");
        let wait = WaitState::default();
        store
            .op_append_message("s1", "assistant".into(), "第一条".into(), true)
            .unwrap();
        let state = MobileState::default();
        state.configure(true, "secret".into());
        let host: Arc<dyn MobileHost> = Arc::new(DirectHost {
            store: store.clone(),
            wait: wait.clone(),
            mirror: None,
        });
        let (cap_status, cap) = http(port, "GET", "/_account/captcha", None);
        assert_eq!(cap_status, 200, "{cap}");
        let (send_status, sent) = http(
            port,
            "POST",
            "/_account/register/email",
            Some(serde_json::json!({
                "email": "owner@example.com",
                "captchaId": cap["id"].as_str().unwrap(),
                "captcha": cap["text"].as_str().expect("expose captcha text"),
            })),
        );
        assert_eq!(send_status, 200, "{sent}");
        let mail = std::fs::read_to_string(&inbox).expect("registration mail");
        let mailed: Value = serde_json::from_str(mail.lines().next().unwrap()).unwrap();
        let code = mailed["text"]
            .as_str()
            .unwrap()
            .split("验证码：")
            .nth(1)
            .unwrap()
            .chars()
            .take(6)
            .collect::<String>();
        let (reg_status, reg) = http(
            port,
            "POST",
            "/_account/register",
            Some(serde_json::json!({
                "email": "owner@example.com",
                "password": "correct-horse",
                "emailCode": code,
                "kind": "desktop",
            })),
        );
        assert_eq!(reg_status, 200, "{reg}");
        let desktop_token = reg["token"].as_str().unwrap().to_string();
        let (login_status, login) = http(
            port,
            "POST",
            "/_account/login",
            Some(serde_json::json!({
                "email": "owner@example.com",
                "password": "correct-horse",
                "kind": "phone",
            })),
        );
        assert_eq!(login_status, 200, "{login}");
        let phone_token = login["token"].as_str().unwrap().to_string();

        let config = RelayConfig {
            url: format!("http://127.0.0.1:{port}"),
            secret: desktop_token,
        };
        // 走生产同一条路（ensure_relay 发代号并起线程），别直接 start()。
        state.ensure_relay(Arc::clone(&host), Some(config.clone()));
        assert_eq!(
            state.relay_snapshot().url.as_deref(),
            Some(config.url.as_str())
        );

        // 桌面上线：pull 通了状态才变 online。
        let mut online = false;
        for _ in 0..50 {
            if state.relay_snapshot().online {
                online = true;
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(online, "desktop never came online against the relay");

        // 手机经中继：s 是这个账号的手机会话。进程密钥和桌面 token 都不是手机凭证。
        let (status, frame) = http(
            port,
            "GET",
            &format!("/api/state?s={phone_token}&view=s1"),
            None,
        );
        assert_eq!(status, 200);
        assert_eq!(frame["activeSession"]["id"], "s1");
        assert_eq!(http(port, "GET", "/api/state?s=wrong", None).0, 401);
        assert_eq!(
            http(port, "GET", "/api/state?k=e2e-relay-secret", None).0,
            401
        );
        // 配对页经中继不给。
        assert_eq!(
            http(port, "GET", &format!("/pair?s={phone_token}"), None).0,
            404
        );
        // 二进制资源走 bodyB64（测试客户端按 UTF-8 lossy 读，只验有实体回来）。
        let (status, icon) = http_raw(port, "GET", "/icon.png", None);
        assert_eq!(status, 200);
        assert!(icon.len() > 8, "png body came back");

        // SSE：首帧立即到，广播一帧再到一帧。
        let mut phone = {
            use std::io::{BufRead, Write};
            let mut stream =
                std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect sse");
            stream
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            let request = format!(
                "GET /api/events?s={phone_token}&client=phone-e2e&view=s1 HTTP/1.1\r\nHost: t\r\nConnection: keep-alive\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).unwrap();
            stream.flush().unwrap();
            let mut reader = std::io::BufReader::new(stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("sse response headers");
                if line == "\r\n" {
                    break;
                }
            }
            reader
        };
        let (event, first) = next_event(&mut phone);
        assert_eq!(event, "state");
        assert_eq!(
            first["activeSession"]["messages"].as_array().unwrap().len(),
            1
        );
        assert_eq!(state.client_count(), 1);
        store
            .op_append_message("s1", "user".into(), "第二条".into(), true)
            .unwrap();
        state.broadcast_state(&store, &wait);
        let (_, second) = next_event(&mut phone);
        assert_eq!(
            second["activeSession"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // 手机断开 → 下一次 frames 拿 410 → 桌面注销客户端。
        drop(phone);
        let mut cleaned = false;
        for _ in 0..100 {
            state.broadcast_state(&store, &wait);
            if state.client_count() == 0 {
                cleaned = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            cleaned,
            "a gone phone must be unregistered after the relay answers 410"
        );

        // The same real relay carries encrypted content and never receives
        // plaintext application frames. Plain remote API access fails closed.
        let key="a".repeat(64);
        let account:crate::account_vault::VaultData=serde_json::from_value(json!({"schemaVersion":1,"revision":2,"activeAccountId":"fixture-account","committedOperationId":"fixture-activation","directPairing":{"credential":key,"generation":2},"workspaceId":"secure-workspace","pendingActivation":null,"remoteIntent":null,"accounts":[{"id":"fixture-account","userId":reg["userId"],"email":"owner@example.com","label":"","credential":config.secret,"status":"saved","lastUsedAt":1,"lastValidatedAt":1}]})).unwrap();
        state.install_account(&account).unwrap();state.configure(true,key.clone());
        state.configure_security(true).unwrap();
        assert_eq!(http(port,"GET",&format!("/api/state?s={phone_token}"),None).0,426);
        let (_,metadata)=http(port,"GET",&format!("/api/connection?s={phone_token}"),None);
        assert_eq!(metadata["userId"],reg["userId"]);assert_eq!(metadata["generation"],2);
        let image_session = "chatgpt-large-image";
        let image = json!({"name":"phone.png","mimeType":"image/png","data":"AQID".repeat(3 * 1024 * 1024)});
        let image_body = crate::wait::markdown_body_with_images("large phone attachment", &[image.clone()]);
        assert!(image_body.len() > 12 * 1024 * 1024);
        let message_id = store.op_append_message_with(image_session, "user".into(), image_body.clone(), true, |row| {
            row.extra.insert("chatgptNativeReceipt".into(), json!({"status":"accepted","images":[image]}));
        }).unwrap();
        assert!(message_id.is_some());
        let channel=super::super::secure::Channel::new(&key,"secure-workspace",metadata["e2ee"]["challenge"].as_str().unwrap(),"secure-http-request",crate::store::now_ms()).unwrap();
        let query = format!("view={image_session}&workspaceId=secure-workspace&generation=2");
        let envelope=serde_json::to_value(channel.seal("request",&json!({"method":"GET","path":"/api/state","query":query,"body":""})).unwrap()).unwrap();
        let (status,ciphertext)=http(port,"POST",&format!("/api/secure?s={phone_token}"),Some(envelope.clone()));assert_eq!(status,200);assert!(!ciphertext.to_string().contains("large phone attachment"));
        let response=channel.open("response",&serde_json::from_value(ciphertext).unwrap()).unwrap();assert_eq!(response["status"],200);
        use base64::{Engine,engine::general_purpose::STANDARD};
        let frame:Value=serde_json::from_slice(&STANDARD.decode(response["bodyB64"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(frame["activeSession"]["id"], image_session);
        assert!(frame["activeSession"]["messages"][0]["body"].as_str() == Some(image_body.as_str()),
            "the relay must deliver the full picture");
        assert!(frame["activeSession"]["chatgptNativeReceipt"].get("images").is_none());
        assert_eq!(http(port,"POST",&format!("/api/secure?s={phone_token}"),Some(envelope)).0,403,"request replay must not reach the application");
        let stream_channel=super::super::secure::Channel::new(&key,"secure-workspace",metadata["e2ee"]["challenge"].as_str().unwrap(),"secure-sse-request",crate::store::now_ms()).unwrap();
        let body=serde_json::to_string(&stream_channel.seal("request",&json!({"method":"GET","path":"/api/events","query":"client=secure-phone&view=s1&workspaceId=secure-workspace&generation=2","body":""})).unwrap()).unwrap();
        let mut socket=std::net::TcpStream::connect(("127.0.0.1",port)).unwrap();socket.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        use std::io::{BufRead,Write};
        write!(socket,"POST /api/secure?s={phone_token} HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",body.len(),body).unwrap();socket.flush().unwrap();let mut reader=std::io::BufReader::new(socket);
        loop{let mut line=String::new();reader.read_line(&mut line).unwrap();if line=="\r\n"{break;}assert!(!line.is_empty());}
        let(event,envelope)=next_event(&mut reader);assert_eq!(event,"encrypted");assert!(!envelope.to_string().contains("第二条"));let packet=stream_channel.open("frame",&serde_json::from_value(envelope).unwrap()).unwrap();assert_eq!(packet["sequence"],1);assert!(packet["frames"][0].as_str().unwrap().contains("event: state"));drop(reader);

        let (tx, rx) = std::sync::mpsc::channel();
        wait.enqueue(crate::mobile::tests::wait_request("image-wait", "s1"), Some("fixture".into()), Some(tx));
        state.set_persist_dir(&scratch);
        let image = "AQID".repeat(160_000);
        let question = "图文断点续传测试";
        let message = json!({"sessionId":"s1","requestId":"original-image-reply","text":question,
            "images":[{"name":"fixture.png","mimeType":"image/png","data":image}]}).to_string();
        let secure_request = |id: &str, method: &str, path: &str, query: &str, body: &str| {
            let channel = super::super::secure::Channel::new(&key, "secure-workspace",
                metadata["e2ee"]["challenge"].as_str().unwrap(), id, crate::store::now_ms()).unwrap();
            let envelope = channel.seal("request", &json!({"method":method,"path":path,
                "query":format!("workspaceId=secure-workspace&generation=2&{query}"),"body":body})).unwrap();
            let (outer, response) = http(port, "POST", &format!("/api/secure?s={phone_token}"), Some(json!(envelope)));
            assert_eq!(outer, 200);
            let reply = channel.open("response", &serde_json::from_value(response).unwrap()).unwrap();
            let value: Value = serde_json::from_slice(&STANDARD.decode(reply["bodyB64"].as_str().unwrap()).unwrap()).unwrap();
            (reply["status"].as_u64().unwrap(), value)
        };
        assert_eq!(secure_request("image-envelope-first", "POST", "/api/reply", "", &message).0, 202);
        rx.recv_timeout(Duration::from_secs(3)).expect("image reached the waiting session");
        for index in 0..80 {
            let (status, value) = secure_request(&format!("image-receipt-{index}"), "GET", "/api/reply-status",
                "sessionId=s1&requestId=original-image-reply", "");
            if status == 200 {
                assert_eq!(value["ok"], true);
                assert_eq!(value["accepted"], true);
                break;
            }
            assert!(status == 202 && index < 79, "receipt did not settle: {value}");
            thread::sleep(Duration::from_millis(10));
        }
        // A second valid encryption of the same application request must be idempotent.
        assert_eq!(secure_request("image-envelope-again", "POST", "/api/reply", "", &message).0, 200);
        store.read(|data| {
            let session = data.sessions.sessions.iter().find(|s| s.id == "s1").unwrap();
            let mut matches = session.messages.iter().filter(|m| m.role == "user" && m.body.contains(question));
            assert!(matches.next().unwrap().body.contains(image.as_str()));
            assert!(matches.next().is_none());
        });

        // 清空配置 = 停出站；快照立刻回到未配置。
        state.ensure_relay(Arc::clone(&host), None);
        assert_eq!(state.relay_snapshot(), RelaySnapshot::default());
        drop(relay);
    }
}
