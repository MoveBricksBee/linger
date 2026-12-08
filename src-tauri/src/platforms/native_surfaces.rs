//! Discover local native windows; never let enumeration order select a callback.
use super::grok_bot_cdp::{self, CdpTarget};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
#[derive(Clone, Copy)]
pub enum Engine {
    Chatgpt,
    Antigravity,
    GrokBot,
}
fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
fn chatgpt_thread_route(route: &str) -> bool {
    let path = route.split(['?', '#']).next().unwrap_or("");
    path.strip_prefix("/local/")
        .is_some_and(|id| valid_uuid(id.trim_end_matches('/')))
}

fn chatgpt_window(raw_url: &str) -> bool {
    let Ok(url) = tauri::Url::parse(raw_url) else {
        return false;
    };
    if !url.as_str().starts_with("app://-/")
        || (url.path() != "/index.html" && !chatgpt_thread_route(url.path()))
    {
        return false;
    }
    // The installed client opens both conversation and utility windows through
    // index.html. Only a local conversation route identifies a chat deep link.
    url.query_pairs()
        .filter(|(key, _)| key.eq_ignore_ascii_case("initialRoute"))
        .all(|(_, route)| chatgpt_thread_route(&route))
}

fn qualifies(engine: Engine, t: &CdpTarget) -> bool {
    let url = t.url.to_ascii_lowercase();
    let plain = url.split(['?', '#']).next().unwrap_or("");
    match engine {
        Engine::Chatgpt => chatgpt_window(&t.url),
        Engine::Antigravity => plain
            .split_once("/c/")
            .is_some_and(|(_, id)| valid_uuid(id.trim_end_matches('/'))),
        Engine::GrokBot => {
            t.title.to_ascii_lowercase().contains("grok")
                || url.contains("renderer")
                || url.contains("app.asar")
        }
    }
}
fn local_socket(url: &str, port: u16) -> bool {
    let Some(rest) = url.strip_prefix("ws://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let Some((host, p)) = authority.rsplit_once(':') else {
        return false;
    };
    matches!(
        host.trim_matches(['[', ']']).to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    ) && p.parse::<u16>().ok() == Some(port)
}
fn select(engine: Engine, port: u16, targets: Vec<CdpTarget>) -> Result<Vec<CdpTarget>, String> {
    let mut seen = HashSet::new();
    let mut pages = Vec::new();
    for target in targets.into_iter().filter(|t| qualifies(engine, t)) {
        if target.id.is_empty() || !seen.insert(target.id.clone()) {
            return Err("原生页面缺少唯一窗口身份".into());
        }
        if !local_socket(&target.ws_url, port) {
            return Err("原生页面的调试端点不属于当前本机端口".into());
        }
        pages.push(target);
    }
    pages.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(pages)
}
pub fn discover(engine: Engine, port: u16) -> Result<Vec<CdpTarget>, String> {
    select(engine, port, grok_bot_cdp::list_page_targets(port)?)
}
pub fn eval_bound(
    engine: Engine,
    port: u16,
    surface: &str,
    expression: &str,
) -> Result<Value, String> {
    let pages = discover(engine, port)?;
    let page = pages
        .iter()
        .find(|p| p.id == surface)
        .ok_or("[decision_not_sent] 原窗口已关闭或换代，请重新核对")?;
    evaluate(&page.ws_url, expression)
}
fn evaluate(ws: &str, expression: &str) -> Result<Value, String> {
    let mut session =
        grok_bot_cdp::CdpSession::connect_with_timeout(ws, std::time::Duration::from_secs(3))?;
    session.eval(expression)
}
#[derive(Default)]
pub struct Cache {
    pages: BTreeMap<String, (Value, bool)>,
    port: Option<u16>,
}
impl Cache {
    pub fn refresh(&mut self, results: Result<Vec<(String, Result<Value, String>)>, String>) {
        for (_, connected) in self.pages.values_mut() {
            *connected = false;
        }
        if let Ok(results) = results {
            for (id, result) in results {
                if let Ok(snapshot) = result {
                    let mut rows = snapshot["threads"]
                        .as_array()
                        .cloned()
                        .unwrap_or_else(|| vec![snapshot]);
                    let previous = self
                        .pages
                        .get(&id)
                        .and_then(|(v, _)| v["threads"].as_array())
                        .cloned()
                        .unwrap_or_default();
                    let row_id = |r: &Value| {
                        r.get("id")
                            .or_else(|| r.get("threadId"))
                            .cloned()
                            .unwrap_or(Value::Null)
                    };
                    for row in &mut rows {
                        if row["available"] == false {
                            if let Some(old) =
                                previous.iter().find(|old| row_id(old) == row_id(row))
                            {
                                *row = old.clone();
                            }
                            row["_observed"] = json!(false);
                        } else {
                            row["_observed"] = json!(true);
                        }
                    }
                    for mut old in previous {
                        if !rows.iter().any(|r| row_id(r) == row_id(&old)) {
                            old["_observed"] = json!(false);
                            rows.push(old);
                        }
                    }
                    self.pages.insert(id, (json!({"threads":rows}), true));
                }
            }
        }
    }
    pub fn poll(&mut self, engine: Engine, port: u16, expression: &str) {
        if self.port != Some(port) {
            self.pages.clear();
            self.port = Some(port);
        }
        let result = discover(engine, port).map(|pages| {
            std::thread::scope(|scope| {
                let workers = pages
                    .into_iter()
                    .map(|page| scope.spawn(move || (page.id, evaluate(&page.ws_url, expression))))
                    .collect::<Vec<_>>();
                workers.into_iter().filter_map(|w| w.join().ok()).collect()
            })
        });
        self.refresh(result);
    }
    pub fn decisions(&self, thread: &str) -> Vec<Value> {
        let mut groups = Vec::<(String, Vec<Value>)>::new();
        for (id, (snapshot, connected)) in &self.pages {
            let rows = snapshot["threads"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![snapshot.clone()]);
            for row in rows {
                let connected = *connected && row["_observed"] != false;
                if row
                    .get("id")
                    .or_else(|| row.get("threadId"))
                    .and_then(Value::as_str)
                    != Some(thread)
                {
                    continue;
                }
                let cards = row["decisions"].as_array().cloned().unwrap_or_else(|| {
                    row.get("decision")
                        .filter(|v| v.is_object())
                        .cloned()
                        .into_iter()
                        .collect()
                });
                for mut card in cards {
                    let Some(raw) = card["bubbleId"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    card["surfaceId"] = json!(id);
                    if let Some(port) = self.port {
                        card["surfacePort"] = json!(port);
                    }
                    card["connected"] = json!(connected);
                    if !connected {
                        card["deliveryState"] = json!("delivery_unknown");
                        card["recoveryHint"] =
                            json!("原窗口连接已中断，请重新核对；可稍后处理此卡");
                    }
                    if let Some((_, cards)) = groups.iter_mut().find(|(key, _)| *key == raw) {
                        cards.push(card);
                    } else {
                        groups.push((raw, vec![card]));
                    }
                }
            }
        }
        groups
            .into_iter()
            .map(|(_, cards)| {
                // A fresh copy supersedes an inaccessible window. Multiple fresh
                // callbacks remain ambiguous and must never choose a default.
                let fresh = cards
                    .iter()
                    .filter(|c| c["connected"] == true)
                    .collect::<Vec<_>>();
                let mut card = fresh.first().copied().unwrap_or(&cards[0]).clone();
                if fresh.len() > 1 {
                    card["surfaceConflict"] = json!(true);
                    card["connected"] = json!(false);
                    card["deliveryState"] = json!("delivery_unknown");
                    card["recoveryHint"] =
                        json!("多个原生窗口报告同一请求，无法确认唯一回调，请在原端处理");
                }
                card
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn native_fixture(wanted: &str, exists: bool) -> Result<Value, String> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for n in 0..if exists { 2 } else { 1 } {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    let mut c = [0];
                    stream.read_exact(&mut c).unwrap();
                    header.extend(c);
                    assert!(header.len() < 8192);
                }
                let header = String::from_utf8(header).unwrap();
                if n == 0 {
                    assert!(header.starts_with("GET /json/list "));
                    let pages=["a","b"].map(|id|json!({"id":id,"type":"page","title":"ChatGPT","url":"app://-/index.html","webSocketDebuggerUrl":format!("ws://127.0.0.1:{port}/devtools/page/{id}")}));
                    let body = serde_json::to_vec(&pages).unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    stream.write_all(&body).unwrap();
                } else {
                    assert!(header.starts_with("GET /devtools/page/b "), "{header}");
                    stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
                    let mut h = [0u8; 2];
                    stream.read_exact(&mut h).unwrap();
                    assert_eq!(h[0], 0x81);
                    let mut len = (h[1] & 127) as usize;
                    if len == 126 {
                        let mut n = [0; 2];
                        stream.read_exact(&mut n).unwrap();
                        len = u16::from_be_bytes(n) as usize;
                    }
                    assert!(len < 65536);
                    let mut mask = [0; 4];
                    stream.read_exact(&mut mask).unwrap();
                    let mut data = vec![0; len];
                    stream.read_exact(&mut data).unwrap();
                    for (i, v) in data.iter_mut().enumerate() {
                        *v ^= mask[i % 4];
                    }
                    let request: Value = serde_json::from_slice(&data).unwrap();
                    assert_eq!(request["method"], "Runtime.evaluate");
                    assert_eq!(request["params"]["expression"], "isolated-native-fixture");
                    let body=serde_json::to_vec(&json!({"id":request["id"],"result":{"result":{"value":{"surface":"b","ok":true}}}})).unwrap();
                    assert!(body.len() < 126);
                    stream.write_all(&[0x81, body.len() as u8]).unwrap();
                    stream.write_all(&body).unwrap();
                }
            }
        });
        let result = eval_bound(Engine::Chatgpt, port, wanted, "isolated-native-fixture");
        server.join().unwrap();
        result
    }
    #[test]
    fn callback_uses_captured_window_and_never_the_first_or_missing_target() {
        assert_eq!(native_fixture("b", true).unwrap()["surface"], "b");
        assert!(native_fixture("missing", false)
            .unwrap_err()
            .starts_with("[decision_not_sent]"));
    }
    #[test]
    fn unloaded_or_hidden_threads_remain_unknown_until_a_fresh_native_view() {
        let mut cache = Cache::default();
        cache.refresh(Ok(vec![("page".into(), Ok(snapshot("pending")))]));
        cache.refresh(Ok(vec![(
            "page".into(),
            Ok(json!({"threads":[{"id":"thread","available":false,"decisions":[]}]})),
        )]));
        assert_eq!(cache.decisions("thread")[0]["connected"], false);
        cache.refresh(Ok(vec![(
            "page".into(),
            Ok(json!({"threadId":"other","decision":null})),
        )]));
        assert_eq!(cache.decisions("thread")[0]["connected"], false);
        cache.refresh(Ok(vec![(
            "page".into(),
            Ok(json!({"threads":[{"id":"thread","available":true,"decisions":[]}]})),
        )]));
        assert!(cache.decisions("thread").is_empty());
    }
    #[test]
    fn native_handshake_timeout_is_bounded() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut c = [0];
                if stream.read_exact(&mut c).is_err() {
                    return;
                }
                request.extend(c);
                if request.len() > 8192 {
                    return;
                }
            }
            let mut c = [0];
            let _ = stream.read(&mut c);
            let _ = stream.flush();
        });
        let started = std::time::Instant::now();
        let result = grok_bot_cdp::CdpSession::connect_with_timeout(
            &format!("ws://127.0.0.1:{port}/devtools/page/stalled"),
            std::time::Duration::from_millis(30),
        );
        assert!(result.is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        server.join().unwrap();
    }
    fn target(id: &str, url: &str) -> CdpTarget {
        CdpTarget {
            id: id.into(),
            title: "ChatGPT".into(),
            url: url.into(),
            ws_url: format!("ws://127.0.0.1:9334/devtools/page/{id}"),
        }
    }
    #[test]
    fn chatgpt_approval_windows_include_local_conversation_deep_links() {
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let route = format!("%2Flocal%2F{id}");
        for primary in [
            "app://-/index.html".to_owned(),
            format!("app://-/local/{id}?view=thread"),
            format!("app://-/index.html?desktopSwitch=1&initialRoute={route}%3Fitem%3D42"),
        ] {
            assert!(
                qualifies(Engine::Chatgpt, &target("chat", &primary)),
                "{primary}"
            );
        }
        for utility in [
            "app://-/index.html?initialRoute=%2Favatar-overlay".to_owned(),
            "app://-/index.html?initialRoute=%2Fspotlight".to_owned(),
            "app://-/index.html?initialRoute=%2Flocal%2Fprovisional".to_owned(),
            format!("app://-/index.html?initialRoute={route}&initialRoute=%2Fspotlight"),
            format!("app://-/detached-window.html?initialRoute={route}"),
            format!("app://-/local/{id}/tools"),
            format!("https://example.invalid/local/{id}"),
        ] {
            assert!(
                !qualifies(Engine::Chatgpt, &target("other", &utility)),
                "{utility}"
            );
        }
    }
    #[test]
    fn windows_are_enumerated_and_nonlocal_or_ambiguous_targets_rejected() {
        let pages = select(
            Engine::Chatgpt,
            9334,
            vec![
                target("b", "app://-/index.html"),
                target("avatar", "app://-/index.html?initialRoute=avatar"),
                target("a", "app://-/index.html"),
            ],
        )
        .unwrap();
        assert_eq!(
            pages.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert!(select(
            Engine::Chatgpt,
            9334,
            vec![
                target("a", "app://-/index.html"),
                target("a", "app://-/index.html")
            ]
        )
        .is_err());
        let mut foreign = target("x", "app://-/index.html");
        foreign.ws_url = "ws://example.invalid:9334/page".into();
        assert!(select(Engine::Chatgpt, 9334, vec![foreign]).is_err());
        assert!(local_socket("ws://[::1]:9334/devtools/page/x", 9334));
        assert!(!local_socket("ws://127.0.0.1:9222/page", 9334));
    }
    fn snapshot(request: &str) -> Value {
        json!({"threads":[{"id":"thread","decisions":[{"bubbleId":request,"kind":"ask_question","ownerId":"owner"}]}]})
    }
    #[test]
    fn a_failed_window_cannot_erase_another_windows_cards_and_recovery_rebinds() {
        let mut cache = Cache::default();
        cache.refresh(Ok(vec![
            ("a".into(), Ok(snapshot("a-request"))),
            ("b".into(), Ok(snapshot("b-request"))),
        ]));
        assert_eq!(cache.decisions("thread").len(), 2);
        cache.refresh(Ok(vec![
            ("a".into(), Err("closed".into())),
            ("b".into(), Ok(snapshot("b-request"))),
        ]));
        let cards = cache.decisions("thread");
        assert_eq!(cards[0]["connected"], false);
        assert_eq!(cards[1]["connected"], true);
        cache.refresh(Ok(vec![
            (
                "a".into(),
                Ok(json!({"threads":[{"id":"thread","decisions":[]}]})),
            ),
            ("b".into(), Ok(snapshot("b-request"))),
        ]));
        assert_eq!(cache.decisions("thread").len(), 1);
        cache.refresh(Err("sleep".into()));
        assert_eq!(cache.decisions("thread")[0]["connected"], false);
    }
    #[test]
    fn duplicate_native_requests_have_no_implicit_writable_owner() {
        let mut cache = Cache::default();
        cache.refresh(Ok(vec![
            ("a".into(), Ok(snapshot("same"))),
            ("b".into(), Ok(snapshot("same"))),
        ]));
        let cards = cache.decisions("thread");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["surfaceConflict"], true);
        assert_eq!(cards[0]["connected"], false);
    }
}
