//! Local HTTP orchestration server for the auto-chat hook (M-B).
//! Blocking `std::net` + thread-per-connection (mirrors `bridge/mod.rs`), zero new deps.
//! Implements the hook↔Rust contract carved from `auto-chat-hook-v052.js`:
//!   POST /auto-chat/register        (hook heartbeat)
//!   GET  /auto-chat/cmd?clientId=   (next command)
//!   POST /auto-chat/status          (task status report)
//!   GET  /auto-chat/task-control?clientId=&taskId=
//!   GET  /linger/composer-success?composerId=&baseline=
//!   GET  /linger/state
//!   POST /linger/composer-cancel

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::decide;
use super::state::AutoChatState;

pub struct AutoChatServer {
    #[allow(dead_code)]
    pub port: u16,
}

// Kept for linger-ui-compat reference; not started by main (linger hook uses the SSE
// linger-bridge transport, not this /auto-chat poll server). See M-C architecture note.
#[allow(dead_code)]
pub fn start(state: AutoChatState, app: AppHandle, port: u16) -> Result<AutoChatServer, String> {
    start_with(state, Some(app), port)
}

pub fn start_with(
    state: AutoChatState,
    app: Option<AppHandle>,
    port: u16,
) -> Result<AutoChatServer, String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("bind auto-chat listener on {port}: {e}"))?;
    let bound = listener
        .local_addr()
        .map_err(|e| format!("read auto-chat addr: {e}"))?
        .port();
    state.set_server_port(bound);

    thread::Builder::new()
        .name("linger-autochat-accept".into())
        .spawn(move || accept_loop(listener, state, app))
        .map_err(|e| format!("spawn auto-chat accept thread: {e}"))?;

    Ok(AutoChatServer { port: bound })
}

fn accept_loop(listener: TcpListener, state: AutoChatState, app: Option<AppHandle>) {
    eprintln!(
        "[autochat] http listening {}",
        listener
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| "127.0.0.1:<unknown>".into())
    );
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let state = state.clone();
                let app = app.clone();
                let _ = thread::Builder::new()
                    .name("linger-autochat-client".into())
                    .spawn(move || {
                        if let Err(e) = handle_client(stream, &state, app.as_ref()) {
                            eprintln!("[autochat] client error: {e}");
                        }
                    });
            }
            Err(e) => eprintln!("[autochat] accept failed: {e}"),
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    body: String,
}

fn handle_client(
    mut stream: TcpStream,
    state: &AutoChatState,
    app: Option<&AppHandle>,
) -> Result<(), String> {
    let request = read_request(&mut stream)?;
    let response = route(&request, state, app);
    write_json(&mut stream, 200, &response)
}

fn read_request(stream: &mut TcpStream) -> Result<Request, String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    // read until end of headers
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos + 4;
            }
            return Err("connection closed before headers complete".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 1_048_576 {
            return Err("request headers too large".into());
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let raw_target = parts.next().unwrap_or("/");
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_target.to_string(), String::new()),
    };

    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().unwrap_or(0);
            }
        }
    }

    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("read body: {e}"))?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
    }
    body_bytes.truncate(content_length.max(body_bytes.len().min(content_length)));
    let body =
        String::from_utf8_lossy(&body_bytes[..content_length.min(body_bytes.len())]).to_string();

    Ok(Request {
        method,
        path,
        query,
        body,
    })
}

fn route(request: &Request, state: &AutoChatState, app: Option<&AppHandle>) -> Value {
    let path = request.path.strip_prefix(crate::legacy_compat::HTTP_PREFIX)
        .map(|suffix| format!("/linger/{suffix}"));
    match (request.method.as_str(), path.as_deref().unwrap_or(request.path.as_str())) {
        ("POST", "/auto-chat/register") => {
            if let Ok(payload) = parse_body(&request.body) {
                state.register_client(&payload);
            }
            json!({ "ok": true })
        }
        ("GET", "/auto-chat/cmd") => {
            let client_id = query_param(&request.query, "clientId").unwrap_or_default();
            state.next_command(&client_id)
        }
        ("POST", "/auto-chat/status") => {
            if let Ok(payload) = parse_body(&request.body) {
                state.apply_status(&payload);
                emit_progress(app, state);
            }
            json!({ "ok": true })
        }
        ("GET", "/auto-chat/task-control") => {
            let client_id = query_param(&request.query, "clientId").unwrap_or_default();
            let task_id = query_param(&request.query, "taskId").unwrap_or_default();
            state.task_control(&client_id, &task_id)
        }
        ("POST", "/linger/composer-cancel") => json!({ "ok": true }),
        ("GET", "/linger/composer-success") => {
            let composer_id = query_param(&request.query, "composerId").unwrap_or_default();
            let baseline =
                query_param(&request.query, "baseline").and_then(|s| s.parse::<u32>().ok());
            let app_state = composer_evidence_state(app, &composer_id);
            let evidence =
                decide::linger_session_success_evidence(&app_state, &composer_id, baseline);
            json!({ "ok": evidence.is_some(), "evidence": evidence })
        }
        ("GET", "/linger/state") => linger_state(app),
        _ => json!({ "ok": false, "error": "not_found" }),
    }
}

fn linger_state(app: Option<&AppHandle>) -> Value {
    let Some(app) = app else {
        return json!({ "sessions": [], "waitSnapshot": Value::Null });
    };
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    crate::commands::app_state_json(&store, Some(&wait), None)
}

/// 取证只看一条会话，别把整库拼出来——理由见 `commands::composer_evidence_state`。
fn composer_evidence_state(app: Option<&AppHandle>, composer_id: &str) -> Value {
    let Some(app) = app else {
        return json!({ "sessions": [], "waitSnapshot": Value::Null });
    };
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    crate::commands::composer_evidence_state(&store, Some(&wait), composer_id)
}

fn emit_progress(app: Option<&AppHandle>, state: &AutoChatState) {
    let Some(app) = app else {
        return;
    };
    if let Err(e) = app.emit("auto-chat:progress", state.progress()) {
        eprintln!("[autochat] emit progress failed: {e}");
    }
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> Result<(), String> {
    let text = serde_json::to_string(body).map_err(|e| format!("serialize: {e}"))?;
    let response = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    stream
        .write_all(response.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    stream.flush().map_err(|e| format!("flush: {e}"))
}

fn parse_body(body: &str) -> Result<Value, String> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(body).map_err(|e| format!("parse body: {e}"))
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(hi << 4 | lo);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::time::Duration;

    fn get(port: u16, path: &str) -> Value {
        request(port, "GET", path, None)
    }

    fn post(port: u16, path: &str, body: Value) -> Value {
        request(port, "POST", path, Some(body))
    }

    fn request(port: u16, method: &str, path: &str, body: Option<Value>) -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let body_text = body.map(|b| b.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_text.len(),
            body_text
        );
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();

        let mut reader = BufReader::new(stream);
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body_buf = vec![0u8; content_length];
        reader.read_exact(&mut body_buf).unwrap();
        serde_json::from_slice(&body_buf).unwrap()
    }

    #[test]
    fn fake_hook_full_roundtrip() {
        let state = AutoChatState::default();
        state.start_batch(super::super::state::StartArgs {
            count: 1,
            selected_client_ids: vec!["c1".into()],
            command_template: Some("do it".into()),
            with_retry: true,
            ..Default::default()
        });
        let server = start_with(state.clone(), None, 0).unwrap();
        let port = server.port;

        // register (heartbeat)
        let reg = post(
            port,
            "/auto-chat/register",
            json!({ "clientId": "c1", "title": "win", "focused": true }),
        );
        assert_eq!(reg["ok"], true);

        // poll command -> batch with one send_with_retry
        let cmd = get(port, "/auto-chat/cmd?clientId=c1");
        assert_eq!(cmd["action"], "batch");
        let task_id = cmd["tasks"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(cmd["tasks"][0]["action"], "send_with_retry");

        // task-control -> keep going (null)
        let ctrl = get(
            port,
            &format!("/auto-chat/task-control?clientId=c1&taskId={task_id}"),
        );
        assert!(ctrl.is_null());

        // report working then done
        post(
            port,
            "/auto-chat/status",
            json!({ "id": task_id, "clientId": "c1", "status": "working", "step": "retrying" }),
        );
        assert_eq!(state.progress()["tasks"][0]["status"], "in_progress");
        post(
            port,
            "/auto-chat/status",
            json!({ "id": task_id, "clientId": "c1", "status": "done", "step": "retry_success" }),
        );

        // batch now done, cmd idle
        let cmd2 = get(port, "/auto-chat/cmd?clientId=c1");
        assert!(cmd2.get("action").is_none());
        assert_eq!(state.progress()["status"], "done");
        assert_eq!(state.progress()["completed"], 1);
    }

    #[test]
    fn composer_success_without_app_is_false() {
        let state = AutoChatState::default();
        let server = start_with(state, None, 0).unwrap();
        let res = get(
            server.port,
            "/linger/composer-success?composerId=c1&baseline=0",
        );
        assert_eq!(res["ok"], false);
    }

    #[test]
    fn legacy_endpoints_keep_their_response_contract() {
        let server = start_with(AutoChatState::default(), None, 0).unwrap();
        let prefix = crate::legacy_compat::HTTP_PREFIX;
        assert_eq!(get(server.port, &format!("{prefix}state")), get(server.port, "/linger/state"));
        assert_eq!(
            get(server.port, &format!("{prefix}composer-success?composerId=c1&baseline=0")),
            get(server.port, "/linger/composer-success?composerId=c1&baseline=0")
        );
        assert_eq!(post(server.port, &format!("{prefix}composer-cancel"), json!({})),
            post(server.port, "/linger/composer-cancel", json!({})));
    }

    #[test]
    fn unknown_route_returns_not_found() {
        let state = AutoChatState::default();
        let server = start_with(state, None, 0).unwrap();
        let res = get(server.port, "/nope");
        assert_eq!(res["ok"], false);
        assert_eq!(res["error"], "not_found");
    }
}
