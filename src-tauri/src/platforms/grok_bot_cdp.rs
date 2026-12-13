//! Minimal plaintext WebSocket + Chrome DevTools Protocol client for Grok Bot UI automation.
//!
//! This is **not** an official local API. Desktop sends drive the TipTap prompt via CDP
//! (editor text insertion and submit button click).
//! Phone sends call the page's `sendJournal.sendPrompt` and read `transcript.snapshotsFor`
//! for one agent id. Those calls must not invoke `selection.select`.
//! Grok Bot 0.66 stages images with `desktop.stageAttachmentFile({filename, file})`.
//! Older builds still expose `stageAttachmentPath({filename, sourcePath})`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

pub const DEFAULT_CDP_PORT: u16 = 9333;
/// Honest control-channel id: CDP UI automation (not a proprietary TCP bridge).
pub const CONTROL_CHANNEL: &str = "cdp-ui";

/// Chromium can bind its debug endpoint to either loopback address family.
pub(crate) fn connect_loopback(port: u16) -> std::io::Result<TcpStream> {
    let timeout = Duration::from_millis(400);
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), timeout)
        .or_else(|_| {
            TcpStream::connect_timeout(&SocketAddr::from((Ipv6Addr::LOCALHOST, port)), timeout)
        })
}

/// Serialize Bot UI automation (focus + type + click) so concurrent Linger
/// sends cannot interleave and land in the wrong Agent chat.
fn cdp_ui_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

const PROMPT_SELECTOR: &str = ".sand-prompt-field";
/// aria-label on the submit button when the field is non-empty (zh-CN UI).
const SEND_ARIA: &str = "发送消息";

pub fn cdp_port() -> u16 {
    #[cfg(test)]
    if let Some(port) = TEST_ACCOUNT_PORT.get() {
        return port;
    }
    std::env::var("LINGER_GROK_BOT_CDP_PORT")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .filter(|p| *p > 0)
        .unwrap_or(DEFAULT_CDP_PORT)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_ACCOUNT_PORT: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
}

pub fn cdp_unreachable_message(port: u16) -> String {
    format!(
        "Grok Bot CDP 不可达 (127.0.0.1:{port})。请退出已运行的 Bot 后用 \
         --remote-debugging-port={port} 冷启动（单实例锁下无法给已运行进程后挂 CDP）。\
         例: Start-Process \"$env:LOCALAPPDATA\\Programs\\Grok Bot\\Grok Bot.exe\" \
         -ArgumentList \"--remote-debugging-port={port}\""
    )
}

#[derive(Debug, Clone)]
pub struct CdpTarget {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
}

/// GET /json/list through either IPv4 or IPv6 loopback.
pub fn list_page_targets(port: u16) -> Result<Vec<CdpTarget>, String> {
    let body = http_get_json(port, "/json/list")?;
    let arr = body
        .as_array()
        .ok_or_else(|| "CDP /json/list did not return an array".to_string())?;
    let mut out = Vec::new();
    for item in arr {
        if item.get("type").and_then(Value::as_str) != Some("page") {
            continue;
        }
        let Some(ws) = item.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
            continue;
        };
        if ws.is_empty() {
            continue;
        }
        out.push(CdpTarget {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            url: item
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            ws_url: ws.to_string(),
        });
    }
    Ok(out)
}

pub fn pick_grok_bot_page(targets: &[CdpTarget]) -> Option<&CdpTarget> {
    targets
        .iter()
        .find(|t| {
            let title_ok = t.title.to_ascii_lowercase().contains("grok");
            let url_ok =
                t.url.contains("renderer") || t.url.contains("app.asar") || t.url.contains("Grok");
            title_ok || url_ok
        })
        .or_else(|| targets.first())
}

pub fn cdp_http_up(port: u16) -> bool {
    http_get_json(port, "/json/version").is_ok()
}

/// 连上指定页面的 websocket，跑一条 `Runtime.evaluate`。调用方自己选页面。
pub fn eval_ws(ws_url: &str, expression: &str) -> Result<Value, String> {
    let mut session = CdpSession::connect(ws_url)?;
    session.eval(expression)
}

/// 连该端口上的第一个 page target 并求值。不要拿去连 Grok Bot 的 9333。
pub fn eval_on_port(port: u16, expression: &str) -> Result<Value, String> {
    let targets = list_page_targets(port)?;
    let page = targets
        .first()
        .ok_or_else(|| format!("CDP 127.0.0.1:{port} 没有页面"))?;
    eval_ws(&page.ws_url, expression)
}

pub(super) fn account_menu_action(action: &str, target: &Value) -> Result<Value, String> {
    let _guard = if action == "readSilent" {
        cdp_ui_lock().try_lock().map_err(|_| "Grok Bot 窗口忙，请稍后重新检测")?
    } else {
        cdp_ui_lock().lock().map_err(|_| "Grok Bot 窗口暂不可用")?
    };
    let port = cdp_port();
    let expression = silent_page_expr(&format!(
        "{}\nreturn await lingerBotAccount({}, {});",
        include_str!("grok_bot_account_ui.js"),
        js_lit(action)?,
        target,
    ));
    with_bot_account_page(port, |session| session.eval(&expression))
        .map_err(|_| "无法打开本机 Grok Bot 的账号菜单，请确认窗口已连接".into())
}

fn with_bot_account_page<T>(
    port: u16,
    run: impl FnOnce(&mut CdpSession) -> Result<T, String>,
) -> Result<T, String> {
    let targets = list_page_targets(port)?;
    let mut matching = targets.iter().filter(|page| {
        let url = page.url.to_ascii_lowercase();
        (url.starts_with("file://") && url.contains("app.asar") && url.contains("/renderer/"))
            || url.starts_with("sand://renderer/")
    }).filter(|page| parse_ws_url(&page.ws_url).is_ok_and(|(host, actual_port, _)| {
        actual_port == port && matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1")
    }));
    let page = matching.next().ok_or("本机 Grok Bot 页面未连接")?;
    if matching.next().is_some() {
        return Err("无法唯一确定本机 Grok Bot 页面".into());
    }
    let mut session = CdpSession::connect_with_timeout(&page.ws_url, Duration::from_secs(2))?;
    let result = run(&mut session);
    session.close();
    result
}

pub(super) fn validate_account_agent(agent_id: &str, expected: &str) -> Result<(), String> {
    verify_account_slot(Some(expected))?;
    let expression = silent_page_expr(&format!(
        "return lingerAccountHasAgent(lingerFindSandServices(), {});", js_lit(agent_id)?
    ));
    let visible = with_bot_account_page(cdp_port(), |session| session.eval(&expression))?;
    if visible != true {
        return Err("当前 Grok Bot 的在线账号中未确认此 Agent".into());
    }
    verify_account_slot(Some(expected))
}

fn verify_account_slot(expected: Option<&str>) -> Result<(), String> {
    if expected.is_some_and(|id| super::grok_bot::read_current_account_id().as_deref() != Some(id)) {
        return Err("Grok Bot 当前登录账号与此会话绑定不同，请切回该账号".into());
    }
    Ok(())
}

/// Type `text` into the prompt, then clear it (no submit). Safe verification.
pub fn cdp_type_only(text: &str) -> Result<Value, String> {
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let port = cdp_port();
    with_page_session(port, |session| {
        focus_and_clear(session)?;
        session
            .call("Input.insertText", json!({ "text": text }))
            .map_err(|e| format!("Input.insertText failed: {e}"))?;
        std::thread::sleep(Duration::from_millis(350));
        let after = session.eval(
            r#"(() => {
              const el = document.querySelector('.sand-prompt-field');
              const send = document.querySelector('button[type=submit][aria-label="发送消息"]')
                || document.querySelector('form.sand-prompt-form button[type=submit]');
              return {
                text: el ? (el.innerText || '') : null,
                sendVisible: !!(send && send.offsetParent !== null),
                sendAria: send ? send.getAttribute('aria-label') : null
              };
            })()"#,
        )?;
        clear_field(session)?;
        Ok(json!({
            "ok": true,
            "mode": "type-only",
            "port": port,
            "afterType": after,
            "cleared": true,
        }))
    })
}

/// Focus prompt, insert text, click send (live agent; disruptive).
pub fn cdp_send(text: &str) -> Result<Value, String> {
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let port = cdp_port();
    with_page_session(port, |session| {
        focus_and_clear(session)?;
        session
            .call("Input.insertText", json!({ "text": text }))
            .map_err(|e| format!("Input.insertText failed: {e}"))?;
        std::thread::sleep(Duration::from_millis(450));
        let clicked = session.eval(
            r#"(() => {
              const send = document.querySelector('button[type=submit][aria-label="发送消息"]')
                || document.querySelector('form.sand-prompt-form button[type=submit]');
              if (!send) return { ok: false, reason: 'no-submit-button' };
              if (send.disabled) return { ok: false, reason: 'submit-disabled' };
              send.click();
              return { ok: true, aria: send.getAttribute('aria-label') };
            })()"#,
        )?;
        let ok = clicked.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            return Err(format!(
                "CDP 未能点击发送按钮: {}",
                clicked
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }
        Ok(json!({
            "ok": true,
            "mode": "send",
            "port": port,
            "clicked": clicked,
            "controlChannel": CONTROL_CHANNEL,
        }))
    })
}

/// One image to drop onto `input.sand-prompt-file-input` before send.
#[derive(Debug, Clone)]
pub struct OutboundImage {
    pub name: String,
    pub mime: String,
    pub data_base64: String,
}

const FALLBACK_SELECTION_JS: &str = r#"
function lingerFallbackSelectedAgent() {
  const rows = [...document.querySelectorAll('.sand-agent-item[data-agent-id]')];
  let selected = rows.filter(row =>
    row.getAttribute('aria-selected') === 'true' || row.getAttribute('aria-current') === 'true' ||
    /(?:^|[\s_-])(?:selected|active|current)(?:[\s_-]|$)/i.test(String(row.className || '')));
  if (!selected.length) selected = rows.filter(row => row.getAttribute('tabindex') === '0');
  if (!selected.length) {
    const title = document.querySelector('.sand-chat-header__name')?.innerText?.trim();
    if (title) selected = rows.filter(row => row.querySelector('.sand-agent-item__name')?.innerText?.trim() === title);
  }
  return selected.length === 1 ? selected[0].getAttribute('data-agent-id') : null;
}
"#;

fn guarded_composer(agent: &str, delivery: &str, action: &str) -> String {
    format!(r#"(() => {{
  {FALLBACK_SELECTION_JS}
  const agent = {agent}, delivery = {delivery};
  if (lingerFallbackSelectedAgent() !== agent)
    return {{ok:false, reason:'agent-changed'}};
  const form = document.querySelector('form.sand-prompt-form');
  const field = document.querySelector('.sand-prompt-field');
  if (!form || !field) return {{ok:false, reason:'composer-unavailable'}};
  const picker = document.querySelector('input.sand-prompt-file-input[type=file]') ||
    form.querySelector('input[type=file]');
  const files = Array.from(picker?.files || []);
  const removeAttachment =
    'button[aria-label*="remove attachment" i], button[aria-label*="移除附件"], button[aria-label*="删除附件"]';
  const previews = Array.from(form.querySelectorAll(
    '.sand-prompt-field img, [data-attachment-id], [data-testid="attachment-preview"], ' + removeAttachment),
    node => [node, node.getAttribute('src'), node.getAttribute('data-attachment-id')]);
  const text = field.innerText || '';
  const key = Symbol.for('linger.grokBot.fallbackDraft');
  const attachmentKey = Symbol.for('linger.grokBot.fallbackAttachments');
  const saved = document[key];
  const staged = document[attachmentKey];
  const same = (a, b) => a.length === b.length && a.every((item, i) => item === b[i]);
  const ownAttachments = staged?.agent === agent && staged.delivery === delivery && staged.form === form &&
    staged.picker === picker && !staged.changed && same(staged.files, files);
  const sameEditor = saved?.agent === agent && saved.delivery === delivery &&
    saved.field === field && saved.form === form;
  const editing = sameEditor && document.activeElement === field;
  const intact = editing && saved.text === (saved.typed && !saved.previews ? text.trim() : text) &&
    (saved.attachments ? ownAttachments && saved.attachments === staged : !files.length && !previews.length);
  const owned = intact && Array.isArray(saved.previews) &&
    saved.previews.length === previews.length && saved.previews.every((item, i) => same(item, previews[i]));
  const empty = !text.trim() && !files.length && !previews.length;
  {action}
}})()"#, agent = json!(agent), delivery = json!(delivery))
}

fn checked_composer(value: &Value) -> Result<(), String> {
    if value["ok"] == true {
        Ok(())
    } else {
        Err(format!("Grok Bot 未能核对原 Agent 或输入框（{}），消息尚未发送",
            value["reason"].as_str().unwrap_or("unknown")))
    }
}

/// Focus `agent_id` in the Bot sidebar, verify selection, then type+send.
///
/// Runs focus / verify / attach / type / click in **one** CDP page session under
/// the UI lock so the message cannot land in whichever Agent happened to be focused.
pub(super) fn cdp_send_to_agent(
    receipt: &DesktopJournalReceipt,
    text: &str,
    images: &[OutboundImage],
    delivery_id: &str,
    queued: bool,
    before_submit: impl FnOnce() -> Result<(), String>,
) -> Result<Value, FallbackSendError> {
    let id = receipt.agent.trim();
    let expected = receipt.expected.as_deref();
    if id.is_empty() {
        return Err(FallbackSendError::BeforeSubmit("agentId 为空".into()));
    }
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let port = cdp_port();
    let mut submitted = false;
    let send = |session: &mut CdpSession| {
        verify_account_slot(expected)?;
        if !queued {
            focus_agent_for_send(session, id)?;
        }
        let progress = session.eval(&guarded_composer(id, delivery_id, r#"
            if (owned) return {ok:true, sealed:true};
            if (intact && !saved.previews)
              return {ok:true, attached:Boolean(saved.attachments), typed:saved.typed};
            if (!empty) return {ok:false, reason:'draft-changed'};
            field.focus();
            if (document.activeElement !== field) return {ok:false, reason:'composer-unavailable'};
            document[key] = {agent, delivery, field, form, text, attachments:null, typed:false};
            return {ok:true};
        "#))?;
        checked_composer(&progress)?;
        if progress["sealed"] != true {
            if !images.is_empty() && progress["attached"] != true {
                attach_outbound_images(session, images, id, delivery_id)?;
                std::thread::sleep(Duration::from_millis(300));
            }
            if !text.is_empty() && progress["typed"] != true {
                // Verify ownership in the same renderer task that writes text.
                let insert = format!(r#"
                    if (!intact || saved.typed || text.trim() || Boolean(saved.attachments) !== {has_images})
                      return {{ok:false, reason:'draft-changed'}};
                    const selection = document.getSelection();
                    selection.selectAllChildren(field);
                    selection.collapseToEnd();
                    if (!document.execCommand('insertText', false, {text}))
                      return {{ok:false, reason:'insert-text'}};
                    saved.text = {text};
                    saved.typed = true;
                    return {{ok:true}};
                "#, text = json!(text), has_images = !images.is_empty());
                checked_composer(&session.eval(&guarded_composer(id, delivery_id, &insert))?)?;
                std::thread::sleep(Duration::from_millis(450));
            } else if text.is_empty() {
                std::thread::sleep(Duration::from_millis(400));
            }
            let save = format!(r#"
                if (!intact || text.trim() !== {text} || Boolean(saved.attachments) !== {has_images})
                  return {{ok:false, reason:'draft-changed'}};
                const proof = {{...saved, text, previews}};
                document[key] = proof;
                const forget = () => {{ if (document[key] === proof) delete document[key]; }};
                form.addEventListener('input', forget, {{capture:true, once:true}});
                form.addEventListener('change', forget, {{capture:true, once:true}});
                return {{ok:true}};
            "#, text = json!(text), has_images = !images.is_empty());
            checked_composer(&session.eval(&guarded_composer(id, delivery_id, &save))?)?;
        }
        verify_account_slot(expected)?;
        let token = json!(receipt.token);
        let arm = guarded_composer(id, delivery_id, &format!(r#"
            {DESKTOP_SEND_RESERVATIONS_JS}
            if (!owned) return {{ok:false, reason:'draft-changed'}};
            const reservations = lingerArmSendReservations();
            reservations.set({token}, {{agent, delivery, draft:saved, revoked:false, started:false}});
            return {{ok:true}};
        "#));
        checked_composer(&session.eval(&arm)?)?;
        let click = guarded_composer(id, delivery_id, &format!(r#"
            {DESKTOP_SEND_RESERVATIONS_JS}
            const fallbackToken = {token};
            const reservation = lingerDesktopReservation(agent, fallbackToken, delivery);
            if (!reservation || reservation.started) return {{ok:false, reason:'submit-token-unavailable'}};
            if (reservation.revoked) return {{ok:false, reason:'submit-token-revoked'}};
            if (!owned || reservation.draft !== saved) return {{ok:false, reason:'draft-changed'}};
            const send = document.querySelector('button[type=submit][aria-label="发送消息"]')
              || document.querySelector('form.sand-prompt-form button[type=submit]');
            if (!send) return {{ ok: false, reason: 'no-submit-button' }};
            if (send.disabled) return {{ ok: false, reason: 'submit-disabled' }};
            reservation.started = true;
            send.click();
            return {{ ok: true, aria: send.getAttribute('aria-label') }};
        "#));
        let click = silent_page_expr(&format!(
            r#"if ({managed} && !lingerAccountHasAgent(lingerFindSandServices(), {id})) {{
                return {{ ok: false, reason: 'account-agent-mismatch' }};
              }}
              return {click};"#,
            managed = expected.is_some(), id = js_lit(id)?,
        ));
        if let Err(error) = before_submit() {
            let _ = session.eval(&desktop_send_reservation(receipt, "forget", delivery_id, true));
            return Err(error);
        }
        submitted = true;
        let clicked = session.eval(&click)?;
        let ok = clicked.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            if matches!(clicked["reason"].as_str(), Some("account-agent-mismatch" | "no-submit-button" | "submit-disabled"
                | "agent-changed" | "draft-changed" | "composer-unavailable" | "submit-token-revoked")) {
                submitted = false;
                let _ = session.eval(&desktop_send_reservation(receipt, "forget", delivery_id, true));
            }
            return Err(format!(
                "CDP 未能点击发送按钮: {}",
                clicked
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }

        // Grok Bot shows「发送失败 / 重新发送」when the gateway rejects the first
        // attempt and then refuses to retry `gateway-command-failed`. A second
        // manual send works. Recover that record here, before the click returns.
        session.set_io_timeout(Duration::from_secs(20));
        match expected.is_none().then(|| desktop_gateway_recover_js(receipt, delivery_id, text.trim())) {
            Some(Ok(expr)) => match session.eval(&expr) {
                Ok(value) => {
                    let state = value.get("state").and_then(Value::as_str).unwrap_or("");
                    let resent = value.get("resent").and_then(Value::as_u64).unwrap_or(0);
                    if resent > 0 || matches!(state, "still-failed" | "hard") {
                        eprintln!(
                            "[grok-bot-cdp] gateway recover agent={id} state={state} resent={resent}"
                        );
                    }
                }
                Err(error) => {
                    eprintln!("[grok-bot-cdp] gateway recover skipped: {error}");
                }
            },
            Some(Err(error)) => eprintln!("[grok-bot-cdp] gateway recover skipped: {error}"),
            None => {}
        }

        // Post-send observe only: click already targeted the verified agent.
        // Some Bot builds briefly clear selection during send animation.
        if let Ok(list) = session.eval(AGENTS_LIST_JS) {
            if let Some(arr) = list.get("agents").and_then(Value::as_array) {
                if let Some(sel) = arr
                    .iter()
                    .find(|a| a.get("selected").and_then(Value::as_bool).unwrap_or(false))
                {
                    if let Some(sid) = sel.get("id").and_then(Value::as_str) {
                        if sid.trim() != id {
                            eprintln!(
                                "[grok-bot-cdp] focus after send want={} got={} (message already clicked)",
                                id,
                                sid.trim()
                            );
                        }
                    }
                }
            }
        }

        Ok(json!({
            "ok": true,
            "mode": "send-to-agent",
            "port": port,
            "agentId": id,
            "clicked": clicked,
            "controlChannel": CONTROL_CHANNEL,
        }))
    };
    let result = if expected.is_some() { with_bot_account_page(port, send) } else { with_page_session(port, send) };
    result.map_err(|error| FallbackSendError::new(error, submitted))
}

#[derive(Debug)]
pub(super) enum FallbackSendError {
    BeforeSubmit(String),
    AfterSubmit(String),
}

impl FallbackSendError {
    fn new(error: String, submitted: bool) -> Self {
        if submitted { Self::AfterSubmit(error) } else { Self::BeforeSubmit(error) }
    }

    #[cfg(test)]
    fn into_message(self) -> String {
        match self {
            Self::BeforeSubmit(error) | Self::AfterSubmit(error) => error,
        }
    }
}

impl From<String> for FallbackSendError {
    fn from(error: String) -> Self {
        Self::BeforeSubmit(error)
    }
}

fn focus_agent_for_send(session: &mut CdpSession, id: &str) -> Result<(), String> {
    // Escape for JS string + CSS attribute selector (ids are [A-Za-z0-9_-]).
    let safe = id
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace('"', "\\\"");
    let mut last_focused: Option<String> = None;
    let mut focused_ok = false;
    for attempt in 0..6u32 {
        let click_expr = format!(
            r#"(() => {{
  const el = document.querySelector('.sand-agent-item[data-agent-id="{safe}"]');
  if (!el) return {{ ok: false, reason: 'not-found' }};
  el.click();
  return {{
ok: true,
id: el.getAttribute('data-agent-id'),
name: ((el.querySelector('.sand-agent-item__name')||{{}}).innerText||'').trim()
  }};
}})()"#
        );
        let clicked = session.eval(&click_expr)?;
        let click_ok = clicked.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !click_ok {
            if attempt == 5 {
                return Err(format!(
                    "CDP 未找到 Agent 行 {}: {}",
                    id,
                    clicked
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        std::thread::sleep(Duration::from_millis(500));
        let list = session.eval(AGENTS_LIST_JS)?;
        let (selected_id, expected_selected) = selected_agent_match(&list, id);
        last_focused = selected_id.clone();
        if expected_selected || selected_id.as_deref() == Some(id) {
            focused_ok = true;
            break;
        }
        eprintln!(
            "[grok-bot-cdp] focus verify before send attempt={} want={} got={:?}",
            attempt + 1,
            id,
            selected_id
        );
    }
    if !focused_ok {
        return Err(format!(
            "Bot focus mismatch before send: want {id}, got {}",
            last_focused.unwrap_or_else(|| "unknown".into())
        ));
    }
    Ok(())
}

const FIND_SAND_SERVICES_JS: &str = r#"
function lingerFindSandServices() {
  const rootEl = document.querySelector('#root') || document.body;
  if (!rootEl) return null;
  const fiberKey = Object.keys(rootEl).find((k) => k.startsWith('__reactContainer'));
  if (!fiberKey) return null;
  let fiber = rootEl[fiberKey];
  if (fiber && fiber.stateNode && fiber.stateNode.current) fiber = fiber.stateNode.current;
  const queue = [fiber];
  const seen = new Set();
  let visited = 0;
  while (queue.length && visited < 8000) {
    const f = queue.shift();
    if (!f || seen.has(f)) continue;
    seen.add(f);
    visited++;
    let dep = f.dependencies && f.dependencies.firstContext;
    let d = 0;
    while (dep && d < 16) {
      const v = dep.memoizedValue;
      if (v && typeof v === 'object' && v.sendJournal && typeof v.sendJournal.sendPrompt === 'function') {
        return v;
      }
      dep = dep.next;
      d++;
    }
    if (f.child) queue.push(f.child);
    if (f.sibling) queue.push(f.sibling);
  }
  return null;
}
function lingerReadAgentId(ctx) {
  try {
    if (ctx.selection && typeof ctx.selection.readCurrentAgentId === 'function') {
      const id = ctx.selection.readCurrentAgentId();
      if (typeof id === 'string' && id) return id;
    }
  } catch (e) {}
  try {
    const snap = ctx.selection && ctx.selection.snapshots && typeof ctx.selection.snapshots.get === 'function'
      ? ctx.selection.snapshots.get() : null;
    if (snap && typeof snap.currentAgentId === 'string' && snap.currentAgentId) return snap.currentAgentId;
  } catch (e) {}
  return null;
}
function lingerAccountHasAgent(ctx, agentId) {
  const rows = ctx?.roster?.snapshots?.get()?.agents?.rows;
  return Array.isArray(rows) && rows.some(row => row.id === agentId);
}
"#;

fn silent_page_expr(body: &str) -> String {
    format!("(async () => {{\n{FIND_SAND_SERVICES_JS}\n{body}\n}})()")
}

fn js_lit(value: &str) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub(super) struct NativeStopRun {
    pub(super) running: Option<bool>,
    pub(super) turn: Option<String>,
    pub(super) nonce: Option<String>,
}

impl NativeStopRun {
    pub(super) fn has_identity(&self) -> bool {
        self.turn.is_some() || self.nonce.is_some()
    }
}

const NATIVE_STOP_RUN_JS: &str = r#"
function lingerNativeStopRun(row, sessionId) {
  const busy = row.isRunningTurn ?? row.isRunning;
  const active = row.activeTurn?.sessionId === sessionId ? row.activeTurn : null;
  return { running: typeof busy === 'boolean' ? busy : null,
    turn: typeof active?.id === 'string' && active.id ? active.id : null,
    nonce: typeof active?.nonce === 'string' && active.nonce ? active.nonce : null };
}
"#;

fn interrupt_agent_page_js(agent_id: &str, session_id: &str, target: Option<&NativeStopRun>) -> Result<String, String> {
    let agent = js_lit(agent_id)?;
    let session = js_lit(session_id)?;
    let target = json!(target);
    Ok(silent_page_expr(&format!(r#"
{NATIVE_STOP_RUN_JS}
const agentId = {agent};
const sessionId = {session};
const target = {target};
const replaced = current => (target.turn && current.turn && target.turn !== current.turn) ||
  (target.nonce && current.nonce && target.nonce !== current.nonce);
const sameTurn = current => (target.turn && target.turn === current.turn) ||
  (target.nonce && target.nonce === current.nonce);
const ctx = lingerFindSandServices();
const roster = ctx && ctx.roster;
if (!roster || typeof roster.interruptAgentRun !== 'function') {{
  return {{ ok: false, reason: 'no-interrupt-agent-run' }};
}}
const before = lingerReadAgentId(ctx);
const snapshot = roster.snapshots && typeof roster.snapshots.get === 'function' ? roster.snapshots.get() : null;
const rows = snapshot && snapshot.agents && Array.isArray(snapshot.agents.rows) ? snapshot.agents.rows : [];
const row = rows.find(row => row && row.id === agentId);
if (!row) {{
  return {{ ok: false, reason: 'agent-not-in-current-roster' }};
}}
if (target) {{
  const current = lingerNativeStopRun(row, sessionId);
  if (replaced(current))
    return {{ok:true, stopOutcome:'replaced'}};
  if (current.running === false && !current.turn && !current.nonce)
    return {{ok:true, stopOutcome:'ended', hadActiveRun:false}};
  if (current.running !== true || !sameTurn(current))
    return {{ok:false, reason:'original-turn-unconfirmed'}};
}}
try {{
  // Always pass sessionId, including the default transcript's empty string.
  // Omitting it would stop other multiplayer/task sessions on the same agent.
  const result = await roster.interruptAgentRun({{ agentId, sessionId }});
  const hadActiveRun = result && (typeof result.hadActiveRun === 'boolean' ? result.hadActiveRun : result.value && result.value.hadActiveRun);
  if (typeof hadActiveRun !== 'boolean') return {{ ok: false, reason: 'invalid-interrupt-result' }};
  if (target) {{
    const active = roster.snapshots?.get()?.agents?.rows?.find(row => row?.id === agentId);
    if (active && replaced(lingerNativeStopRun(active, sessionId))) return {{ok:true, stopOutcome:'replaced'}};
  }}
  const after = lingerReadAgentId(ctx);
  return {{ ok: true, agentId, sessionId, hadActiveRun, before, after, switched: before !== after }};
}} catch (error) {{
  return {{ ok: false, reason: 'interrupt-failed', error: String(error && error.message || error) }};
}}
"#)))
}

/// Interrupt exactly one Bot transcript through the same RPC as its native Stop
/// button. This does not select an agent or restart either desktop application.
pub fn cdp_interrupt_agent_run(agent_id: &str, session_id: &str) -> Result<Value, String> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() { return Err("缺少 Grok Bot Agent id，未停止任何会话".into()); }
    let expression = interrupt_agent_page_js(agent_id, session_id, None)?;
    let _guard = cdp_ui_lock().lock().map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    with_page_session(cdp_port(), |session| {
        session.set_io_timeout(Duration::from_secs(15));
        let result = session.eval(&expression)?;
        warn_if_selection_moved("interrupt", &result);
        if result.get("ok").and_then(Value::as_bool) == Some(true) { return Ok(result); }
        Err(format!("Grok Bot 中断失败（{}）：{}，本地等待保持不变",
            result.get("reason").and_then(Value::as_str).unwrap_or("unknown"),
            result.get("error").and_then(Value::as_str).unwrap_or("当前 Bot 未提供可用的会话停止接口")))
    })
}

pub(super) fn cdp_capture_stop_run(receipt: &DesktopJournalReceipt) -> Result<NativeStopRun, String> {
    let expression = silent_page_expr(&format!(r#"
{NATIVE_STOP_RUN_JS}
const rows = lingerFindSandServices()?.roster?.snapshots?.get()?.agents?.rows;
const matches = Array.isArray(rows) ? rows.filter(row => row?.id === {}) : [];
return matches.length === 1 ? lingerNativeStopRun(matches[0], '') : null;
"#, json!(receipt.agent)));
    let _guard = cdp_ui_lock().lock().map_err(|_| "Grok Bot 窗口暂不可用")?;
    let result = with_receipt_page(receipt, |session| {
        session.set_io_timeout(Duration::from_secs(2));
        session.eval(&expression)
    })?;
    serde_json::from_value(result).map_err(|error| error.to_string())
}

pub(super) fn cdp_stop_pending_run(receipt: &DesktopJournalReceipt, target: &NativeStopRun) -> Result<Value, String> {
    let expression = interrupt_agent_page_js(&receipt.agent, "", Some(target))?;
    let _guard = cdp_ui_lock().lock().map_err(|_| "Grok Bot 窗口暂不可用")?;
    let result = with_receipt_page(receipt, |session| {
        session.set_io_timeout(Duration::from_secs(15));
        session.eval(&expression)
    })?;
    warn_if_selection_moved("interrupt", &result);
    if result["ok"] == true { return Ok(result); }
    Err(result["reason"].as_str().unwrap_or("original-turn-unconfirmed").to_owned())
}

/// After the composer click, replay a gateway failure the way the「重新发送」
/// button does. Only a record that failed in the last few seconds is touched.
fn desktop_gateway_recover_js(receipt: &DesktopJournalReceipt, delivery: &str, prompt: &str) -> Result<String, String> {
    let agent_lit = js_lit(&receipt.agent)?;
    let prompt_lit = js_lit(prompt)?;
    Ok(silent_page_expr(&format!(
        "const agentId = {agent_lit};\nconst prompt = {prompt_lit};\nconst token = {};\nconst delivery = {};\n{DESKTOP_SEND_RESERVATIONS_JS}\n{DESKTOP_GATEWAY_RECOVER_JS}",
        json!(receipt.token), json!(delivery),
    )))
}

fn warn_if_selection_moved(op: &str, value: &Value) {
    if value
        .get("switched")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        eprintln!(
            "[grok-bot-cdp] {op} moved selection before={:?} after={:?}; not calling select",
            value.get("before"),
            value.get("after")
        );
    }
}

struct StagedFile {
    name: String,
    path: String,
}

struct StagedCleanup(Vec<StagedFile>);

impl Drop for StagedCleanup {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = std::fs::remove_file(&file.path);
        }
    }
}

fn image_ext(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => "png",
    }
}

/// Filename accepted by Grok Bot `stageAttachmentFile`: no slash, no NUL, and an extension.
fn silent_image_filename(image: &OutboundImage) -> String {
    let ext = image_ext(&image.mime);
    let raw = image.name.trim();
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let mut safe: String = base
        .chars()
        .map(|ch| {
            if ch == '\0' || ch.is_control() {
                '-'
            } else {
                ch
            }
        })
        .take(180)
        .collect();
    safe = safe
        .trim_matches(|ch: char| ch == '.' || ch == ' ')
        .to_string();
    if safe.is_empty() {
        return format!("image.{ext}");
    }
    let has_ext = std::path::Path::new(&safe)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.is_empty());
    if !has_ext {
        safe = format!("{safe}.{ext}");
    }
    safe
}

fn write_silent_image_files(images: &[OutboundImage]) -> Result<Vec<StagedFile>, String> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let dir = std::env::temp_dir().join("linger-phone-images");
    std::fs::create_dir_all(&dir).map_err(|e| format!("图片暂存目录创建失败: {e}"))?;
    let mut out = Vec::with_capacity(images.len());
    for (index, image) in images.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(image.data_base64.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD
                    .decode(image.data_base64.as_bytes())
            })
            .map_err(|_| format!("图片「{}」数据无效，未发送", image.name))?;
        if bytes.is_empty() {
            return Err(format!("图片「{}」是空的，未发送", image.name));
        }
        let name = silent_image_filename(image);
        let ext = image_ext(&image.mime);
        let disk: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                    ch
                } else {
                    '-'
                }
            })
            .take(40)
            .collect();
        let file = dir.join(format!("{}-{index}-{disk}", crate::store::now_ms()));
        let file = if file.extension().is_some() {
            file
        } else {
            file.with_extension(ext)
        };
        std::fs::write(&file, &bytes).map_err(|e| format!("图片暂存失败: {e}"))?;
        out.push(StagedFile {
            name,
            path: file.to_string_lossy().into_owned(),
        });
    }
    Ok(out)
}

fn silent_send_attachments(files: &[StagedFile], images: &[OutboundImage]) -> Value {
    Value::Array(
        files
            .iter()
            .zip(images.iter())
            .map(|(file, image)| {
                json!({
                    "name": file.name,
                    "path": file.path,
                    "mime": image.mime,
                    "data": image.data_base64,
                })
            })
            .collect(),
    )
}

fn journal_send_page_js(
    receipt: &DesktopJournalReceipt,
    delivery_id: &str,
    prompt: &str,
    attachments: &Value,
    foreground: bool,
) -> Result<String, String> {
    let agent_lit = js_lit(&receipt.agent)?;
    let prompt_lit = js_lit(prompt)?;
    let attachments_lit = serde_json::to_string(attachments).map_err(|e| e.to_string())?;
    let token = json!(receipt.token);
    let delivery = json!(delivery_id);
    let verify_account = receipt.expected.is_some();
    Ok(silent_page_expr(&format!(
        "const agentId = {agent_lit};\nconst prompt = {prompt_lit};\nconst attachments = {attachments_lit};\nconst verifyAccount = {verify_account};\nconst desktopToken = {token};\nconst deliveryId = {delivery};\nconst foreground = {foreground};\n{DESKTOP_SEND_RESERVATIONS_JS}\n{STAGE_METHODS_JS}\n{SILENT_SEND_JS}"
    )))
}

pub(super) const JOURNAL_UNKNOWN: &str =
    "[delivery_unknown] Grok Bot 发送结果待核对，请查看对应 Agent 的原投递";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) struct DesktopJournalReceipt {
    pub(super) token: String,
    pub(super) agent: String,
    pub(super) expected: Option<String>,
    pub(super) account: Option<String>,
    pub(super) nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) renderer: Option<SendRenderer>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) struct SendRenderer {
    frame: String,
    loader: String,
}

fn send_renderer(session: &mut CdpSession) -> Option<SendRenderer> {
    let tree = session.call("Page.getFrameTree", json!({})).ok()?;
    let frame = &tree["frameTree"]["frame"];
    Some(SendRenderer {
        frame: frame["id"].as_str().filter(|id| !id.is_empty())?.to_owned(),
        loader: frame["loaderId"].as_str().filter(|id| !id.is_empty())?.to_owned(),
    })
}

pub(super) enum DesktopJournalSend {
    Unsupported,
    Rejected(String),
    Accepted(DesktopJournalReceipt),
    Pending(DesktopJournalReceipt),
}

const DESKTOP_SEND_RESERVATIONS_JS: &str = r#"
const desktopReservations = Symbol.for('linger.grokBot.desktopReservations');
function lingerDesktopReservation(agent, token, delivery) {
  const reservation = document[desktopReservations]?.get(token);
  return reservation?.agent === agent && (delivery == null || reservation.delivery === delivery) ? reservation : null;
}
function lingerJournalReservation(ctx, agent, token, delivery) {
  const reservation = lingerDesktopReservation(agent, token, delivery);
  return reservation?.journal && reservation.journal === ctx?.sendJournal ? reservation : null;
}
function lingerArmSendReservations() {
  const reservations = document[desktopReservations] ??= new Map();
  const hook = Symbol.for('linger.grokBot.reservationPagehide');
  if (!document[hook]) {
    document[hook] = true;
    globalThis.addEventListener?.('pagehide', () => {
      for (const reservation of reservations.values()) reservation.revoked = true;
    }, {capture:true});
  }
  return reservations;
}
"#;

fn desktop_send_reservation(receipt: &DesktopJournalReceipt, action: &str, delivery: &str, dom: bool) -> String {
    silent_page_expr(&format!(
        r#"
{DESKTOP_SEND_RESERVATIONS_JS}
const agent = {agent}, token = {token}, action = {action}, delivery = {delivery};
const ctx = {dom} ? null : lingerFindSandServices();
if (!{dom} && (!ctx || ({check_agent} && !lingerAccountHasAgent(ctx, agent)))) return null;
if (action === 'arm' || action === 'armSilent') {{
  if (action === 'arm' && lingerReadAgentId(ctx) !== agent) return false;
  const reservations = lingerArmSendReservations();
  if (reservations.has(token)) return false;
  reservations.set(token, {{agent, delivery, journal: ctx.sendJournal, revoked: false, started: false}});
  return true;
}}
const reservation = {dom} ? lingerDesktopReservation(agent, token, delivery)
  : lingerJournalReservation(ctx, agent, token);
if (!reservation || (reservation.delivery != null && reservation.delivery !== delivery)) return null;
if (action === 'forget') return document[desktopReservations].delete(token);
if (action === 'revokeUnsent' && reservation.started) return null;
reservation.revoked = true;
return {{started: reservation.started === true, accepted: reservation.proof?.accepted === true,
  nonce: reservation.proof?.nonce || null}};
"#,
        agent = json!(receipt.agent), token = json!(receipt.token), action = json!(action), delivery = json!(delivery),
        check_agent = receipt.expected.is_some() || action == "arm",
    ))
}

#[derive(serde::Deserialize)]
pub(super) struct RevokedPageSend {
    pub(super) started: bool,
    pub(super) accepted: bool,
    pub(super) nonce: Option<String>,
}

fn update_send_reservation(
    receipt: &DesktopJournalReceipt,
    delivery: &str,
    dom: bool,
    action: &str,
) -> Result<Value, String> {
    let _guard = cdp_ui_lock().lock().map_err(|_| "Grok Bot 窗口暂不可用")?;
    with_receipt_page(receipt, |session| {
        session.set_io_timeout(Duration::from_secs(2));
        session.eval(&desktop_send_reservation(receipt, action, delivery, dom))
    })
}

fn with_receipt_page<T>(
    receipt: &DesktopJournalReceipt, run: impl FnOnce(&mut CdpSession) -> Result<T, String>,
) -> Result<T, String> {
    if receipt.account != super::grok_bot::read_current_account_id() {
        return Err("Grok Bot 登录账号已变化".into());
    }
    let check = |session: &mut CdpSession| {
        verify_account_slot(receipt.expected.as_deref())?;
        let result = run(session)?;
        if receipt.account != super::grok_bot::read_current_account_id() {
            return Err("Grok Bot 登录账号已变化".into());
        }
        Ok(result)
    };
    if receipt.expected.is_some() {
        with_bot_account_page(cdp_port(), check)
    } else {
        with_page_session(cdp_port(), check)
    }
}

pub(super) fn cdp_reloaded_journal_accepted(receipt: &DesktopJournalReceipt) -> bool {
    let Some(original) = &receipt.renderer else { return false; };
    if receipt.account.is_none() || receipt.nonce.is_none() { return false; }
    let Ok(_guard) = cdp_ui_lock().lock() else { return false; };
    let probe = desktop_journal_probe(receipt);
    with_receipt_page(receipt, |session| {
        session.set_io_timeout(Duration::from_secs(2));
        let Some(current) = send_renderer(session) else { return Ok(false); };
        // The old frame's pagehide cancels its renderer promises, including
        // documents retained by the back/forward cache.
        if current.frame != original.frame || current.loader == original.loader { return Ok(false); }
        Ok(session.eval(&probe)? == true && send_renderer(session) == Some(current))
    }).unwrap_or(false)
}

pub(super) fn cdp_revoke_page_send(
    receipt: &DesktopJournalReceipt, delivery: &str, dom: bool, unsent_only: bool,
) -> Result<Option<RevokedPageSend>, String> {
    let action = if unsent_only { "revokeUnsent" } else { "revoke" };
    let result = update_send_reservation(receipt, delivery, dom, action)?;
    serde_json::from_value(result).map_err(|error| error.to_string())
}

pub(super) fn cdp_forget_page_send(receipt: &DesktopJournalReceipt, delivery: &str, dom: bool) {
    let _ = update_send_reservation(receipt, delivery, dom, "forget");
}

fn desktop_journal_probe(receipt: &DesktopJournalReceipt) -> String {
    let durable_nonce = receipt.account.as_ref().and(receipt.nonce.as_ref());
    silent_page_expr(&format!(
        r#"
{DESKTOP_SEND_RESERVATIONS_JS}
const ctx = lingerFindSandServices();
const agent = {agent};
if (!lingerAccountHasAgent(ctx, agent)) return false;
const proof = lingerJournalReservation(ctx, agent, {token})?.proof
  ?? document[Symbol.for('linger.grokBot.desktopDelivery')];
const originalPage = proof?.token === {token} && proof.agentId === agent && proof.journal === ctx.sendJournal;
if (originalPage && proof.accepted) return true;
const nonce = originalPage ? proof.nonce : {native_nonce};
if (!nonce) return false;
const records = ctx.sendJournal.snapshots?.get()?.records;
const matches = Array.isArray(records) ? records.filter(row =>
    row?.nonce === nonce && row.agentId === agent) : [];
if (matches.length !== 1) return false;
const row = matches[0];
if (row.phase !== 'accepted-awaiting-echo' || row.failedAtMs != null) return false;
if (!originalPage) return true;
const input = row.input || row.draftRecovery;
const files = row.input?.attachments ?? row.draftRecovery?.attachments ?? [];
return String(input?.prompt ?? '') === proof.prompt && Array.isArray(files) &&
  files.length === proof.files.length && proof.files.every((path, i) => files[i]?.path === path);
"#,
        token = json!(receipt.token),
        agent = json!(receipt.agent),
        native_nonce = json!(durable_nonce)
    ))
}

pub(super) fn cdp_desktop_journal_accepted(receipt: &DesktopJournalReceipt) -> bool {
    let Ok(_guard) = cdp_ui_lock().lock() else {
        return false;
    };
    if receipt.account != super::grok_bot::read_current_account_id() {
        return false;
    }
    let probe = desktop_journal_probe(receipt);
    let read = |session: &mut CdpSession| {
        verify_account_slot(receipt.expected.as_deref())?;
        session.set_io_timeout(Duration::from_secs(2));
        session.eval(&probe)
    };
    let port = cdp_port();
    let recovered = if receipt.expected.is_some() {
        with_bot_account_page(port, read)
    } else {
        with_page_session(port, read)
    };
    recovered.is_ok_and(|value| value == true)
}

/// Unsupported means that read-only capability checks declined the journal path.
/// After staging or calling the journal, the caller must keep this route.
pub(super) fn cdp_desktop_journal_send(
    agent_id: &str,
    delivery_id: Option<&str>,
    text: &str,
    images: &[OutboundImage],
    expected: Option<&str>,
    show_target: bool,
    before_send: impl FnOnce(&DesktopJournalReceipt) -> Result<(), String>,
) -> Result<DesktopJournalSend, String> {
    let _guard = cdp_ui_lock().lock().map_err(|_| "Grok Bot 窗口暂不可用")?;
    let port = cdp_port();
    let receipt = DesktopJournalReceipt {
        token: crate::store::gen_id("grok-bot-journal-"),
        agent: agent_id.to_owned(),
        expected: expected.map(str::to_owned),
        account: super::grok_bot::read_current_account_id(),
        nonce: None,
        renderer: None,
    };
    let delivery_id = delivery_id.unwrap_or(&receipt.token);
    let capability = silent_page_expr(&format!(
        r#"
{STAGE_METHODS_JS}
const ctx = lingerFindSandServices();
if (!ctx) return false;
const stage = lingerAttachmentMethods(ctx);
try {{
  return (!{requires_images} || Boolean(stage.file || stage.path)) &&
    Array.isArray(ctx.sendJournal.snapshots?.get?.()?.records);
}} catch (_) {{
  return false;
}}
"#,
        requires_images = !images.is_empty()
    ));
    let send = |session: &mut CdpSession| {
        verify_account_slot(expected)?;
        if session.eval(&capability)? != true {
            return Ok(DesktopJournalSend::Unsupported);
        }
        if show_target {
            focus_agent_for_send(session, agent_id)?;
        }
        verify_account_slot(expected)?;
        let staged = StagedCleanup(write_silent_image_files(images)?);
        let attachments = silent_send_attachments(&staged.0, images);
        let mut receipt = receipt.clone();
        let renderer = send_renderer(session);
        let expr = journal_send_page_js(&receipt, delivery_id, text, &attachments, true)?;
        if receipt.account != super::grok_bot::read_current_account_id() {
            return Err("Grok Bot 登录账号已变化，消息尚未发送".into());
        }
        if session.eval(&desktop_send_reservation(&receipt, "arm", delivery_id, false))? != true {
            return Err("Grok Bot 当前页面或 Agent 已变化，消息尚未发送".into());
        }
        receipt.renderer = renderer.filter(|before| send_renderer(session).as_ref() == Some(before));
        if receipt.account != super::grok_bot::read_current_account_id() {
            let _ = session.eval(&desktop_send_reservation(&receipt, "forget", delivery_id, false));
            return Err("Grok Bot 登录账号已变化，消息尚未发送".into());
        }
        if let Err(error) = before_send(&receipt) {
            let _ = session.eval(&desktop_send_reservation(&receipt, "forget", delivery_id, false));
            return Err(error);
        }
        session.set_io_timeout(Duration::from_secs(25));
        let Ok(value) = session.eval(&expr) else {
            return Ok(DesktopJournalSend::Pending(receipt));
        };
        receipt.nonce = value["nonce"].as_str().filter(|nonce| !nonce.is_empty()).map(str::to_owned);
        if value["ok"] == true {
            return Ok(DesktopJournalSend::Accepted(receipt));
        }
        let reason = value["reason"].as_str().unwrap_or("");
        let outcome = match reason {
            "account-agent-mismatch" | "selection-changed" | "journal-token-revoked" => DesktopJournalSend::Rejected(
                "Grok Bot 账号或所选 Agent 已变化，消息尚未发送".into(),
            ),
            "no-send-prompt" | "no-stage-attachment" | "journal-not-ready" => DesktopJournalSend::Rejected(
                "Grok Bot 投递能力已变化，消息尚未发送".into(),
            ),
            reason if reason.starts_with("stage-") => DesktopJournalSend::Rejected(
                "Grok Bot 暂存图片失败，消息尚未发送".into(),
            ),
            _ => return Ok(DesktopJournalSend::Pending(receipt)),
        };
        let _ = session.eval(&desktop_send_reservation(&receipt, "forget", delivery_id, false));
        Ok(outcome)
    };
    if expected.is_some() {
        with_bot_account_page(port, send)
    } else {
        with_page_session(port, send)
    }
}

/// Send text to `agent_id` through the in-page journal. Does not deep-link or
/// click the sidebar. Images are staged with `stageAttachmentFile` (Blob bytes)
/// or, on older builds, `stageAttachmentPath`, then passed as `{path, name}`.
/// Fails closed when `sendPrompt` or staging is missing.
///
/// A dropped handshake or a 5xx body comes back as `gateway-command-failed`.
/// Grok Bot does not retry that class, so the first send shows「发送失败」and a
/// second manual send works. The page script retries the same journal record
/// (`resendFailed` when one was journaled, otherwise the same `sendPrompt`)
/// before surfacing the error. A fresh `sendPrompt` is only used when the
/// first attempt left nothing in flight, so a stuck nonce is not duplicated.
pub(super) fn cdp_silent_send(
    receipt: &DesktopJournalReceipt,
    delivery_id: &str,
    text: &str,
    images: &[OutboundImage],
    before_submit: impl FnOnce() -> Result<(), String>,
) -> Result<Value, FallbackSendError> {
    let id = receipt.agent.trim();
    let expected = receipt.expected.as_deref();
    let prompt = text.trim();
    if id.is_empty() {
        return Err(FallbackSendError::BeforeSubmit("agentId 为空".into()));
    }
    if prompt.is_empty() && images.is_empty() {
        return Err(FallbackSendError::BeforeSubmit("空消息".into()));
    }
    let staged = StagedCleanup(write_silent_image_files(images)?);
    let attachments = silent_send_attachments(&staged.0, images);
    let expr = journal_send_page_js(receipt, delivery_id, prompt, &attachments, false)?;
    let port = cdp_port();
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let mut submitted = false;
    let send = |session: &mut CdpSession| {
        verify_account_slot(expected)?;
        if session.eval(&desktop_send_reservation(receipt, "armSilent", delivery_id, false))? != true {
            return Err("Grok Bot 静默发送页面或 Agent 暂不可用，消息尚未发送".into());
        }
        // The retry loop waits out a few fast TLS failures inside one evaluate.
        session.set_io_timeout(Duration::from_secs(25));
        if let Err(error) = before_submit() {
            let _ = session.eval(&desktop_send_reservation(receipt, "forget", delivery_id, false));
            return Err(error);
        }
        submitted = true;
        let value = session.eval(&expr)?;
        warn_if_selection_moved("silent send", &value);
        if value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(value);
        }
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        if value["dispatchStarted"] == false || matches!(reason,
            "no-stage-attachment" | "account-agent-mismatch" | "no-send-prompt" | "journal-token-revoked") || reason.starts_with("stage-")
        {
            submitted = false;
            let _ = session.eval(&desktop_send_reservation(receipt, "forget", delivery_id, false));
        }
        let detail = value.get("error").and_then(Value::as_str).unwrap_or("");
        let note = match reason {
            "no-stage-attachment" => "当前 Grok Bot 不能暂存图片，未发送".to_string(),
            "stage-too-large" => "图片超过 Grok Bot 的大小限制，未发送".to_string(),
            "stage-empty" => "图片是空的，未发送".to_string(),
            "stage-failed" => "Grok Bot 暂存图片失败，未发送".to_string(),
            "account-agent-mismatch" => "Grok Bot 当前账号未确认此 Agent，未发送".to_string(),
            "no-send-prompt" => "当前 Grok Bot 没有静默发送接口，未发送".to_string(),
            "send-prompt-threw" if detail.contains("attachment-commit-failed") => {
                "图片没交到 Grok Bot，消息没发出。请再发一次。".to_string()
            }
            "send-prompt-threw" => format!(
                "Grok Bot 发送失败：{}",
                if detail.is_empty() { "unknown" } else { detail }
            ),
            other if other.starts_with("stage-") => "Grok Bot 暂存图片失败，未发送".to_string(),
            other => format!("手机静默发送失败（{other}），没有切换 Grok Bot 会话"),
        };
        Err(note)
    };
    let result = if expected.is_some() { with_bot_account_page(port, send) } else { with_page_session(port, send) };
    drop(staged);
    result.map_err(|error| FallbackSendError::new(error, submitted))
}

/// Workflow retries are owned by its durable outbox. Check the named agent
/// and submit once in a single page evaluation, without selecting a chat.
pub(super) fn workflow_send(agent: &str, prompt: &str) -> Result<Value, String> {
    let expr = silent_page_expr(&format!(
        "const agentId = {}; const prompt = {};\n{}",
        js_lit(agent)?, js_lit(prompt)?, WORKFLOW_SEND_JS
    ));
    let _guard = cdp_ui_lock().lock().map_err(|_| "grok-bot cdp lock")?;
    with_page_session(cdp_port(), |session| session.eval(&expr))
}

const WORKFLOW_SEND_JS: &str = r#"
const ctx = lingerFindSandServices();
const rows = ctx?.roster?.snapshots?.get()?.agents?.rows;
const row = Array.isArray(rows) && rows.find(r => r.id === agentId);
const running = row ? row.isRunningTurn ?? row.isRunning : null;
if (typeof running !== 'boolean' || typeof ctx?.sendJournal?.sendPrompt !== 'function')
  return { rejected: true };
if (running) return { busy: true };
await ctx.sendJournal.sendPrompt({ agentId, prompt });
return { accepted: true };
"#;

const STAGE_METHODS_JS: &str = r#"
function lingerAttachmentMethods(ctx) {
  const desktop = ctx.desktop;
  return {
    file: typeof desktop?.stageAttachmentFile === 'function'
      ? desktop.stageAttachmentFile.bind(desktop) : null,
    path: typeof desktop?.stageAttachmentPath === 'function'
      ? desktop.stageAttachmentPath.bind(desktop)
      : (typeof ctx.stageAttachmentPath === 'function' ? ctx.stageAttachmentPath.bind(ctx)
        : (typeof desktop?.stagePath === 'function' ? desktop.stagePath.bind(desktop) : null)),
  };
}
"#;

const SILENT_SEND_JS: &str = r#"
const ctx = lingerFindSandServices();
if (!ctx) return { ok: false, reason: 'no-send-prompt' };
if (verifyAccount && !lingerAccountHasAgent(ctx, agentId)) return { ok: false, reason: 'account-agent-mismatch' };
const before = lingerReadAgentId(ctx);
if (foreground && (before !== agentId || !lingerAccountHasAgent(ctx, agentId))) {
  return { ok: false, reason: 'selection-changed' };
}
const reservation = lingerJournalReservation(ctx, agentId, desktopToken, deliveryId);
if (!reservation || reservation.started) return { ok: false, reason: 'journal-token-unavailable' };
if (reservation.revoked) return { ok: false, reason: 'journal-token-revoked' };
function liveReservation() {
  const live = lingerFindSandServices();
  if ((verifyAccount || foreground) && !lingerAccountHasAgent(live, agentId)) return null;
  return lingerJournalReservation(live, agentId, desktopToken, deliveryId);
}
function maySubmit() {
  return !reservation.revoked && liveReservation() === reservation;
}
const files = Array.isArray(attachments) ? attachments : [];
const { file: stageFileFn, path: stagePathFn } = lingerAttachmentMethods(ctx);
if (files.length && !stageFileFn && !stagePathFn) {
  return { ok: false, reason: 'no-stage-attachment', before, after: before, switched: false };
}
function lingerBytesFromB64(data) {
  let s = String(data).replace(/-/g, '+').replace(/_/g, '/').replace(/\s/g, '');
  const pad = s.length % 4;
  if (pad) s += '='.repeat(4 - pad);
  const bin = atob(s);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i) & 255;
  return bytes;
}
let error = null;
let stageReason = null;
let dispatchStarted = false;
const staged = [];
try {
  for (const file of files) {
    if (reservation.revoked) return { ok: false, reason: 'journal-token-revoked' };
    let path = '';
    if (stageFileFn && typeof file.data === 'string' && file.data) {
      const bytes = lingerBytesFromB64(file.data);
      // Blob, not File: a synthetic File can make webUtils.getPathForFile throw
      // inside the preload, and then the bytes never reach stageAttachmentBytes.
      const blob = new Blob([bytes], { type: file.mime || 'application/octet-stream' });
      const stagedFile = await stageFileFn({ filename: file.name || 'image', file: blob });
      if (stagedFile && stagedFile.ok !== false && typeof stagedFile.path === 'string' && stagedFile.path) {
        path = stagedFile.path;
      } else if (!stagePathFn || !file.path) {
        const why = stagedFile && stagedFile.reason ? String(stagedFile.reason) : 'empty';
        stageReason = 'stage-' + why;
        throw new Error(stageReason);
      }
    }
    if (!path) {
      if (!stagePathFn || !file.path) {
        stageReason = 'no-stage-attachment';
        throw new Error(stageReason);
      }
      const stagedPath = await stagePathFn({ filename: file.name, sourcePath: file.path });
      if (typeof stagedPath === 'string') path = stagedPath;
      else if (stagedPath && typeof stagedPath === 'object') {
        if (stagedPath.ok === false && !stagedPath.path) {
          stageReason = 'stage-' + String(stagedPath.reason || 'failed');
          throw new Error(stageReason);
        }
        path = stagedPath.path || stagedPath.stagedPath || stagedPath.filePath || '';
      }
    }
    if (!path) {
      stageReason = stageReason || 'stage-empty';
      throw new Error(stageReason);
    }
    staged.push({ path: path, name: file.name || 'image' });
  }
  if (reservation.revoked) return { ok: false, reason: 'journal-token-revoked' };
  if (!maySubmit() || reservation.started) return { ok: false, reason: 'journal-token-unavailable' };
  if (foreground && lingerReadAgentId(lingerFindSandServices()) !== agentId) {
    return { ok: false, reason: 'selection-changed' };
  }
  const initial = foreground ? lingerJournalRecords(ctx.sendJournal, true) : null;
  if (foreground && !initial) return { ok: false, reason: 'journal-not-ready' };
  const proof = { token: desktopToken, agentId, journal: ctx.sendJournal, accepted: false, nonce: null,
    prompt, files: staged.map(asset => asset.path) };
  reservation.proof = proof;
  reservation.started = true;
  dispatchStarted = true;
  if (foreground) {
    error = await lingerDesktopDispatch(ctx.sendJournal, proof, initial);
  } else if (verifyAccount) {
    const result = await lingerDispatchPrompt(ctx.sendJournal);
    if (typeof result?.nonce === 'string') proof.nonce = result.nonce;
  } else {
    error = await lingerSendWithRetry(ctx.sendJournal);
  }
  proof.accepted = !error;
} catch (e) {
  error = String(e && e.message || e);
}
const after = lingerReadAgentId(ctx);
const nonce = reservation.proof?.nonce ?? null;
if (stageReason) return { ok: false, reason: stageReason, error, before, after, switched: before !== after };
if (error) return { ok: false, reason: 'send-prompt-threw', error, before, after, switched: before !== after, nonce, dispatchStarted };
return { ok: true, before, after, switched: before !== after, nonce };

function lingerHttpStatusOf(err, text) {
  if (err && typeof err === 'object' && typeof err.httpStatus === 'number') {
    const n = err.httpStatus;
    if (n >= 100 && n <= 599) return n;
  }
  const s = String(text || '').toLowerCase();
  const tagged = s.match(/(?:http\s*|status\s*|failed:\s*)([1-5]\d\d)\b/);
  if (tagged) return Number(tagged[1]);
  if (s.includes('bad gateway')) return 502;
  if (s.includes('service unavailable')) return 503;
  if (s.includes('gateway timeout')) return 504;
  return 0;
}
function lingerTransientSendError(err) {
  const text = String((err && err.message) || err || '');
  const s = text.toLowerCase();
  if (!s) return false;
  if (s.includes('before secure tls') || s.includes('socket disconnected')) return true;
  if (s.includes('econnreset') || s.includes('etimedout') || s.includes('econnrefused') || s.includes('enotfound')) return true;
  if (s.includes('fetch failed') || s.includes('socket hang up')) return true;
  if (s.includes('gateway-transport-failed') || s.includes('gateway-unreachable')) return true;
  // The box upload flaps: commit returns null and sendPrompt throws this
  // before anything is journaled, so repeating the same staged file is safe.
  if (s.includes('attachment-commit-failed')) return true;
  // Grok Bot turns every non-2xx sendPrompt body into gateway-command-failed
  // and then does not retry it. A 4xx refusal must stay failed. A 5xx, a
  // dropped handshake, or a status-less gateway failure is the one that
  // succeeds on the next manual send.
  if (s.includes('gateway-command-failed') || s.includes('gateway sendprompt failed')) {
    const status = lingerHttpStatusOf(err, text);
    if (status === 408 || status === 429 || status >= 500) return true;
    if (status === 400 || status === 401 || status === 403 || status === 404 || status === 409 || status === 422) return false;
    if (s.includes('invalid agent') || s.includes('unauthorized') || s.includes('forbidden') || s.includes('access denied') || s.includes('exceeds the maximum') || s.includes('unsupported agent')) return false;
    return true;
  }
  return false;
}
function lingerSleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}
function lingerJournalRecords(journal, requireReady = false) {
  const store = journal && journal.snapshots;
  if (!store || typeof store.get !== 'function') return null;
  try {
    const value = store.get();
    return Array.isArray(value?.records) ? value.records : requireReady ? null : [];
  } catch (error) {
    if (requireReady) return null;
    throw error;
  }
}
function lingerPromptOf(rec) {
  if (!rec) return '';
  if (rec.input && rec.input.prompt != null) return String(rec.input.prompt);
  if (rec.draftRecovery && rec.draftRecovery.prompt != null) return String(rec.draftRecovery.prompt);
  return '';
}
function lingerInFlight(records, agentId, promptText) {
  if (!Array.isArray(records)) return null;
  const want = String(promptText || '').trim();
  let inflight = false;
  for (const rec of records) {
    if (!rec || rec.agentId !== agentId || rec.failedAtMs != null) continue;
    if (lingerPromptOf(rec).trim() !== want) continue;
    if (rec.phase === 'accepted-awaiting-echo') return 'accepted';
    if (rec.phase === 'dispatching' || rec.phase === 'queued' || rec.phase === 'prepared') inflight = true;
  }
  return inflight ? 'inflight' : null;
}
function lingerNewestFailed(records, agentId, promptText) {
  if (!Array.isArray(records)) return null;
  const want = String(promptText || '').trim();
  const now = Date.now();
  let best = null;
  for (const rec of records) {
    if (!rec || rec.agentId !== agentId || rec.failedAtMs == null) continue;
    if (typeof rec.nonce !== 'string' || !rec.nonce) continue;
    if (now - Number(rec.failedAtMs) > 20000) continue;
    if (want && lingerPromptOf(rec).trim() !== want) continue;
    if (!best || Number(rec.failedAtMs) >= Number(best.failedAtMs)) best = rec;
  }
  return best;
}
async function lingerDispatchPrompt(journal) {
  if (!maySubmit()) throw new Error('journal-submission-revoked');
  if (staged.length) {
    return journal.sendPrompt({ agentId, prompt, attachments: staged });
  }
  return journal.sendPrompt({ agentId, prompt });
}
async function lingerDesktopDispatch(journal, proof, initial) {
  const seen = new Set(initial.map(record => record?.nonce).filter(Boolean));
  let nonce = null;
  try {
    const result = await lingerDispatchPrompt(journal);
    if (typeof result?.nonce === 'string' && result.nonce && !seen.has(result.nonce)) {
      proof.nonce = result.nonce;
    }
    return null;
  } catch (error) {
    nonce = typeof error?.nonce === 'string' && error.nonce && !seen.has(error.nonce) ? error.nonce : null;
    proof.nonce = nonce;
    if (!lingerTransientSendError(error)) return String(error?.message || error);
    if (!nonce) return 'journal-result-unknown';
  }
  let retried = false;
  for (const delay of [250, 500, 1000]) {
    await lingerSleep(delay);
    if (!maySubmit()) return 'journal-submission-revoked';
    const live = lingerFindSandServices();
    if (live?.sendJournal !== journal || !lingerAccountHasAgent(live, agentId)) return 'journal-owner-changed';
    const records = lingerJournalRecords(journal, true);
    if (!Array.isArray(records)) return 'journal-unavailable';
    const matching = records.filter(record => {
      if (typeof record?.nonce !== 'string' || !record.nonce || seen.has(record.nonce) ||
          record.agentId !== agentId || lingerPromptOf(record) !== prompt) return false;
      if (record.nonce !== nonce) return false;
      const references = record.input?.attachments ?? record.draftRecovery?.attachments ?? [];
      return Array.isArray(references) && references.length === staged.length &&
        staged.every((asset, i) => references[i]?.path === asset.path);
    });
    if (matching.length !== 1) continue;
    const record = matching[0];
    if (record.phase === 'accepted-awaiting-echo' && record.failedAtMs == null) return null;
    if (record.failedAtMs == null || retried || typeof journal.resendFailed !== 'function') continue;
    if (!maySubmit()) return 'journal-submission-revoked';
    retried = true;
    try {
      await journal.resendFailed({ nonce: record.nonce });
      return null;
    } catch (_) {}
  }
  return 'journal-result-unknown';
}
async function lingerReplayFailed(journal, records) {
  const failed = lingerNewestFailed(records, agentId, prompt);
  if (!failed || typeof journal.resendFailed !== 'function') return 'miss';
  if (!maySubmit()) throw new Error('journal-submission-revoked');
  await journal.resendFailed({ nonce: failed.nonce });
  return 'replayed';
}
async function lingerSendWithRetry(journal) {
  const gaps = [350, 800, 1500];
  let last = 'unknown';
  try {
    await lingerDispatchPrompt(journal);
    return null;
  } catch (e) {
    last = String(e && e.message || e);
    if (!lingerTransientSendError(e)) return last;
  }
  for (let i = 0; i < gaps.length; i++) {
    await lingerSleep(gaps[i]);
    if (!maySubmit()) return 'journal-submission-revoked';
    const records = lingerJournalRecords(journal);
    const flight = lingerInFlight(records, agentId, prompt);
    if (flight === 'accepted') return null;
    if (flight === 'inflight') {
      // The nonce is already journaled. Flush that record instead of minting another.
      if (typeof journal.reconcileWithHost === 'function') {
        try { journal.reconcileWithHost(); } catch (_) {}
      }
      await lingerSleep(450);
      const again = lingerInFlight(lingerJournalRecords(journal), agentId, prompt);
      if (again === 'accepted' || again == null) return null;
      continue;
    }
    try {
      if (await lingerReplayFailed(journal, records) === 'replayed') return null;
    } catch (e) {
      last = String(e && e.message || e);
      if (!lingerTransientSendError(e)) return last;
      continue;
    }
    try {
      await lingerDispatchPrompt(journal);
      return null;
    } catch (e) {
      last = String(e && e.message || e);
      if (!lingerTransientSendError(e)) return last;
    }
  }
  return last;
}
"#;

const DESKTOP_GATEWAY_RECOVER_JS: &str = r#"
const ctx = lingerFindSandServices();
const journal = ctx && ctx.sendJournal;
if (!journal || typeof journal.resendFailed !== 'function') {
  return { ok: true, state: 'no-journal', resent: 0 };
}
const started = Date.now();
let resent = 0;
const gaps = [500, 800, 1200, 1800];
for (let i = 0; i < gaps.length; i++) {
  await lingerSleep(gaps[i]);
  const reservation = lingerDesktopReservation(agentId, token, delivery);
  if (!reservation || reservation.revoked || lingerFindSandServices()?.sendJournal !== journal) {
    return { ok: true, state: 'cancelled', resent };
  }
  const records = lingerJournalRecords(journal);
  const flight = lingerInFlight(records, agentId, prompt);
  if (flight === 'accepted') return { ok: true, state: 'accepted', resent };
  if (flight === 'inflight') {
    if (typeof journal.reconcileWithHost === 'function') {
      try { journal.reconcileWithHost(); } catch (_) {}
    }
    continue;
  }
  const failed = lingerNewestFailed(records, agentId, prompt);
  if (!failed || Number(failed.failedAtMs) < started - 5000) continue;
  if (resent >= 2) return { ok: true, state: 'still-failed', resent };
  try {
    await journal.resendFailed({ nonce: failed.nonce });
    resent += 1;
    return { ok: true, state: 'replayed', resent };
  } catch (_) {
    resent += 1;
  }
}
return { ok: true, state: resent ? 'still-failed' : 'pending', resent };

function lingerSleep(ms) {
  return new Promise(resolve => setTimeout(resolve, ms));
}
function lingerJournalRecords(journal) {
  const store = journal && journal.snapshots;
  if (!store || typeof store.get !== 'function') return null;
  const value = store.get();
  if (!value || !Array.isArray(value.records)) return [];
  return value.records;
}
function lingerPromptOf(rec) {
  if (!rec) return '';
  if (rec.input && rec.input.prompt != null) return String(rec.input.prompt);
  if (rec.draftRecovery && rec.draftRecovery.prompt != null) return String(rec.draftRecovery.prompt);
  return '';
}
function lingerInFlight(records, agentId, promptText) {
  if (!Array.isArray(records)) return null;
  const want = String(promptText || '').trim();
  let inflight = false;
  for (const rec of records) {
    if (!rec || rec.agentId !== agentId || rec.failedAtMs != null) continue;
    if (want && lingerPromptOf(rec).trim() !== want) continue;
    if (rec.phase === 'accepted-awaiting-echo') return 'accepted';
    if (rec.phase === 'dispatching' || rec.phase === 'queued' || rec.phase === 'prepared') inflight = true;
  }
  return inflight ? 'inflight' : null;
}
function lingerNewestFailed(records, agentId, promptText) {
  if (!Array.isArray(records)) return null;
  const want = String(promptText || '').trim();
  const now = Date.now();
  let best = null;
  for (const rec of records) {
    if (!rec || rec.agentId !== agentId || rec.failedAtMs == null) continue;
    if (typeof rec.nonce !== 'string' || !rec.nonce) continue;
    if (now - Number(rec.failedAtMs) > 20000) continue;
    if (want && lingerPromptOf(rec).trim() !== want) continue;
    if (!best || Number(rec.failedAtMs) >= Number(best.failedAtMs)) best = rec;
  }
  return best;
}
"#;

/// Read one agent's journal without changing the visible chat.
///
/// `entries` are slimmed to the fields the replica parser understands.
/// `working` follows the page helper `isRunningTurn ?? isRunning`.
pub fn cdp_silent_transcript(agent_id: &str) -> Result<Value, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("agentId 为空".into());
    }
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let agent_lit = js_lit(id)?;
    let body = format!("const agentId = {agent_lit};\n{SILENT_TRANSCRIPT_JS}");
    let expr = silent_page_expr(&body);
    let port = cdp_port();
    with_page_session(port, |session| {
        let value = session.eval(&expr)?;
        warn_if_selection_moved("silent transcript", &value);
        if value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return Ok(value);
        }
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        Err(format!("手机静默转录读取失败（{reason}）"))
    })
}

pub(super) fn cdp_agent_running(agent: &str, expected: Option<&str>) -> Result<bool, String> {
    let _guard = cdp_ui_lock().lock().map_err(|_| "grok-bot cdp ui lock poisoned")?;
    let expression = silent_page_expr(&format!(
        r#"
        const rows = lingerFindSandServices()?.roster?.snapshots?.get()?.agents?.rows;
        const row = Array.isArray(rows) && rows.find(row => row.id === {});
        return row ? row.isRunningTurn ?? row.isRunning ?? null : null;
        "#,
        js_lit(agent)?,
    ));
    let read = |session: &mut CdpSession| {
        verify_account_slot(expected)?;
        session.eval(&expression)?.as_bool().ok_or_else(|| "Grok Bot 未确认原 Agent 的运行状态".into())
    };
    if expected.is_some() { with_bot_account_page(cdp_port(), read) } else { with_page_session(cdp_port(), read) }
}

const SILENT_TRANSCRIPT_JS: &str = r#"
const ctx = lingerFindSandServices();
if (!ctx || !ctx.transcript || typeof ctx.transcript.snapshotsFor !== 'function') {
  return { ok: false, reason: 'no-transcript' };
}
const before = lingerReadAgentId(ctx);
try {
  if (typeof ctx.transcript.prefetch === 'function') await ctx.transcript.prefetch(agentId);
} catch (e) {}
let store = null;
try {
  store = ctx.transcript.snapshotsFor(agentId);
} catch (e) {
  const after = lingerReadAgentId(ctx);
  return { ok: false, reason: 'snapshot-threw', error: String(e && e.message || e), before, after, switched: before !== after };
}
const snap = store && typeof store.get === 'function' ? store.get() : null;
const after = lingerReadAgentId(ctx);
const entriesIn = snap && Array.isArray(snap.entries) ? snap.entries : [];
const entries = [];
for (const e of entriesIn) {
  if (!e || typeof e !== 'object') continue;
  if (e.kind === 'message') {
    entries.push({
      kind: 'message',
      role: typeof e.role === 'string' ? e.role : '',
      content: typeof e.content === 'string' ? e.content : '',
      isStreaming: !!e.isStreaming,
    });
  } else if (e.kind === 'send-message') {
    const msg = e.message && typeof e.message === 'object' ? e.message : {};
    entries.push({
      kind: 'send-message',
      isStreaming: !!e.isStreaming,
      message: {
        content: typeof msg.content === 'string' ? msg.content : '',
        isStreaming: !!msg.isStreaming,
      },
    });
  }
}
let working = null;
try {
  const roster = ctx.roster && ctx.roster.snapshots && typeof ctx.roster.snapshots.get === 'function'
    ? ctx.roster.snapshots.get() : null;
  const rows = roster && roster.agents && Array.isArray(roster.agents.rows) ? roster.agents.rows : [];
  const row = rows.find((r) => r && r.id === agentId);
  if (row && typeof (row.isRunningTurn ?? row.isRunning) === 'boolean')
    working = row.isRunningTurn ?? row.isRunning;
} catch (e) {}
return {
  ok: true,
  entries,
  working,
  before,
  after,
  switched: before !== after,
  loadState: snap && snap.loadState || null,
};
"#;

fn attach_outbound_images(
    session: &mut CdpSession,
    images: &[OutboundImage],
    agent: &str,
    delivery_id: &str,
) -> Result<(), String> {
    let specs: Vec<Value> = images
        .iter()
        .map(|img| {
            json!({
                "name": img.name,
                "mime": img.mime,
                "data": img.data_base64,
            })
        })
        .collect();
    let payload = serde_json::to_string(&specs).map_err(|e| e.to_string())?;
    let payload_js = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let attach = format!(r#"
  if (!intact || !empty || saved.attachments) return {{ok:false, reason:'draft-changed'}};
  const specs = JSON.parse({payload_js});
  if (!picker) return {{ ok: false, reason: 'no-file-input' }};
  let dt;
  try {{ dt = new DataTransfer(); }} catch (e) {{ return {{ ok: false, reason: 'no-data-transfer' }}; }}
  for (const spec of specs) {{
    const bin = atob(spec.data);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i) & 255;
    dt.items.add(new File([bytes], spec.name || 'image', {{ type: spec.mime || 'image/png' }}));
  }}
  staged?.watch.abort();
  const attempt = {{agent, delivery, form, picker, files: Array.from(dt.files), watch: new AbortController()}};
  document[attachmentKey] = attempt;
  saved.attachments = attempt;
  picker.files = dt.files;
  picker.dispatchEvent(new Event('input', {{ bubbles: true }}));
  picker.dispatchEvent(new Event('change', {{ bubbles: true }}));
  // A preview can be removed even while the picker retains its original files.
  const detectEdit = event => {{
    if (event.target?.matches?.('input[type=file]') || event.target?.closest?.(removeAttachment) ||
        event.dataTransfer?.files?.length || event.clipboardData?.files?.length) {{
      attempt.changed = true;
      attempt.watch.abort();
    }}
  }};
  for (const event of ['change', 'click', 'drop', 'paste'])
    form.addEventListener(event, detectEdit, {{capture: true, signal: attempt.watch.signal}});
  return {{ ok: true, count: dt.files.length }};
"#);
    let value = session.eval(&guarded_composer(agent, delivery_id, &attach))?;
    if value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(());
    }
    Err(format!(
        "Grok Bot 未能挂上图片（{}），文字未发送",
        value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
    ))
}

fn with_page_session<T>(
    port: u16,
    f: impl FnOnce(&mut CdpSession) -> Result<T, String>,
) -> Result<T, String> {
    let targets = match list_page_targets(port) {
        Ok(t) => t,
        Err(e) => {
            return Err(format!("{} ({e})", cdp_unreachable_message(port)));
        }
    };
    let page = pick_grok_bot_page(&targets).ok_or_else(|| {
        format!("CDP 已监听 :{port} 但没有 page target。请确认 Grok Bot 窗口已打开。")
    })?;
    let mut session =
        CdpSession::connect(&page.ws_url).map_err(|e| format!("CDP WebSocket 连接失败: {e}"))?;
    session
        .call("Runtime.enable", json!({}))
        .map_err(|e| format!("Runtime.enable failed: {e}"))?;
    let out = f(&mut session);
    session.close();
    out
}

/// Parse AGENTS_LIST_JS result: (selected_or_matched_id, expected_is_selected).
fn selected_agent_match(list: &Value, want: &str) -> (Option<String>, bool) {
    let focused_name = list
        .get("focusedName")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut selected_id: Option<String> = None;
    let mut expected_selected = false;
    if let Some(arr) = list.get("agents").and_then(Value::as_array) {
        for item in arr {
            let sid = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if sid.is_empty() {
                continue;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let selected = item
                .get("selected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let name_match = focused_name.as_deref() == Some(name.as_str());
            if sid == want && (selected || name_match) {
                expected_selected = true;
                selected_id = Some(sid);
                break;
            }
            if selected && selected_id.is_none() {
                selected_id = Some(sid);
            }
        }
    }
    (selected_id, expected_selected)
}

fn focus_and_clear(session: &mut CdpSession) -> Result<(), String> {
    let focused = session.eval(
        r#"(() => {
          const el = document.querySelector('.sand-prompt-field');
          if (!el) return false;
          el.focus();
          return true;
        })()"#,
    )?;
    if focused.as_bool() != Some(true) {
        return Err(format!(
            "找不到提示框选择器 {PROMPT_SELECTOR}（Grok Bot UI 可能已改版）"
        ));
    }
    clear_field(session)?;
    Ok(())
}

fn clear_field(session: &mut CdpSession) -> Result<(), String> {
    // Match probe: Input.dispatchKeyEvent Ctrl+A then Backspace
    session.call(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyDown",
            "modifiers": 2,
            "key": "a",
            "code": "KeyA",
            "windowsVirtualKeyCode": 65
        }),
    )?;
    session.call(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyUp",
            "modifiers": 2,
            "key": "a",
            "code": "KeyA",
            "windowsVirtualKeyCode": 65
        }),
    )?;
    session.call(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyDown",
            "key": "Backspace",
            "code": "Backspace",
            "windowsVirtualKeyCode": 8
        }),
    )?;
    session.call(
        "Input.dispatchKeyEvent",
        json!({
            "type": "keyUp",
            "key": "Backspace",
            "code": "Backspace",
            "windowsVirtualKeyCode": 8
        }),
    )?;
    let _ = SEND_ARIA;
    Ok(())
}

fn http_get_json(port: u16, path: &str) -> Result<Value, String> {
    let mut stream = connect_loopback(port)
        .map_err(|e| format!("CDP loopback connection failed on port {port} (IPv4/IPv6): {e}"))?;
    let authority = stream.peer_addr().map_err(|e| format!("CDP peer address: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("CDP HTTP write failed: {e}"))?;
    // Electron's CDP HTTP endpoint often leaves the TCP connection open even after
    // `Connection: close`, so `read_to_end` times out (Win error 10060). Read until
    // Content-Length is satisfied instead of waiting for EOF.
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if http_response_body_complete(&buf) {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if http_response_body_complete(&buf) {
                    break;
                }
                return Err(format!("CDP HTTP read failed: {e}"));
            }
            Err(e) => return Err(format!("CDP HTTP read failed: {e}")),
        }
    }
    let raw = String::from_utf8_lossy(&buf);
    let body = raw
        .split("\r\n\r\n")
        .nth(1)
        .or_else(|| raw.split("\n\n").nth(1))
        .ok_or_else(|| "CDP HTTP response missing body".to_string())?;
    serde_json::from_str(body.trim()).map_err(|e| format!("CDP JSON parse failed: {e}"))
}

fn http_response_body_complete(buf: &[u8]) -> bool {
    let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let headers = &buf[..sep];
    let body = &buf[sep + 4..];
    let headers_str = String::from_utf8_lossy(headers);
    for line in headers_str.split("\r\n") {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            if let Ok(n) = rest.trim().parse::<usize>() {
                return body.len() >= n;
            }
        }
    }
    false
}

pub(crate) struct CdpSession {
    stream: TcpStream,
    read_buf: Vec<u8>,
    next_id: u64,
}

impl CdpSession {
    pub(crate) fn connect(ws_url: &str) -> Result<Self, String> {
        Self::connect_with_timeout(ws_url,Duration::from_secs(15))
    }
    pub(crate) fn connect_with_timeout(ws_url:&str,timeout:Duration)->Result<Self,String>{
        let (host, port, path) = parse_ws_url(ws_url)?;
        let loopback = matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost");
        let mut stream = (if loopback{connect_loopback(port)}else{TcpStream::connect((host.as_str(), port))})
            .map_err(|e| format!("tcp connect {host}:{port}: {e}"))?;
        let authority = if loopback {
            stream.peer_addr().map_err(|e| format!("CDP peer address: {e}"))?.to_string()
        } else if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        stream.set_read_timeout(Some(timeout)).ok();
        stream.set_write_timeout(Some(timeout)).ok();

        let key_bytes: [u8; 16] = {
            let t = crate::store::now_ms() as u64;
            let p = std::process::id() as u64;
            let mut b = [0u8; 16];
            b[0..8].copy_from_slice(&t.to_le_bytes());
            b[8..12].copy_from_slice(&(p as u32).to_le_bytes());
            b[12..16].copy_from_slice(&(port as u32).to_le_bytes());
            b
        };
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("ws handshake write: {e}"))?;

        let mut hdr = Vec::new();
        let mut tmp = [0u8; 1];
        loop {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| format!("ws handshake read: {e}"))?;
            if n == 0 {
                return Err("ws handshake: connection closed".into());
            }
            hdr.push(tmp[0]);
            if hdr.len() >= 4 && hdr[hdr.len() - 4..] == *b"\r\n\r\n" {
                break;
            }
            if hdr.len() > 8192 {
                return Err("ws handshake: header too large".into());
            }
        }
        let header = String::from_utf8_lossy(&hdr);
        if !header.starts_with("HTTP/1.1 101") && !header.contains(" 101 ") {
            return Err(format!(
                "ws handshake rejected: {}",
                header.lines().next().unwrap_or("")
            ));
        }

        Ok(Self {
            stream,
            read_buf: Vec::new(),
            next_id: 0,
        })
    }

    pub(crate) fn set_io_timeout(&self, timeout: Duration) {
        self.stream.set_read_timeout(Some(timeout)).ok();
        self.stream.set_write_timeout(Some(timeout)).ok();
    }

    pub(crate) fn send_command(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({ "id": id, "method": method, "params": params });
        self.write_text(&msg.to_string())?;
        Ok(id)
    }

    pub(crate) fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send_command(method, params)?;
        loop {
            let frame = self.read_text_frame()?;
            let v: Value =
                serde_json::from_str(&frame).map_err(|e| format!("CDP response JSON: {e}"))?;
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = v.get("error") {
                    return Err(err.to_string());
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    pub(crate) fn eval(&mut self, expression: &str) -> Result<Value, String> {
        let result = self.call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true
            }),
        )?;
        if let Some(details) = result.get("exceptionDetails") {
            return Err(format!("Runtime.evaluate exception: {details}"));
        }
        Ok(result
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn write_text(&mut self, text: &str) -> Result<(), String> {
        let payload = text.as_bytes();
        let mut frame = Vec::with_capacity(2 + 4 + payload.len() + 10);
        frame.push(0x81);
        let mask_bit = 0x80u8;
        if payload.len() < 126 {
            frame.push(mask_bit | (payload.len() as u8));
        } else if payload.len() <= 65535 {
            frame.push(mask_bit | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(mask_bit | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("ws write: {e}"))
    }

    fn read_text_frame(&mut self) -> Result<String, String> {
        loop {
            while self.read_buf.len() < 2 {
                self.pump()?;
            }
            let b0 = self.read_buf[0];
            let b1 = self.read_buf[1];
            let opcode = b0 & 0x0f;
            let masked = (b1 & 0x80) != 0;
            let mut len = (b1 & 0x7f) as u64;
            let mut idx = 2usize;
            if len == 126 {
                while self.read_buf.len() < idx + 2 {
                    self.pump()?;
                }
                len = u16::from_be_bytes([self.read_buf[idx], self.read_buf[idx + 1]]) as u64;
                idx += 2;
            } else if len == 127 {
                while self.read_buf.len() < idx + 8 {
                    self.pump()?;
                }
                let mut lb = [0u8; 8];
                lb.copy_from_slice(&self.read_buf[idx..idx + 8]);
                len = u64::from_be_bytes(lb);
                idx += 8;
            }
            let mask_len = if masked { 4 } else { 0 };
            let total = idx + mask_len + (len as usize);
            while self.read_buf.len() < total {
                self.pump()?;
            }
            let mut payload = self.read_buf[idx + mask_len..total].to_vec();
            if masked {
                let mask = &self.read_buf[idx..idx + 4];
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            self.read_buf.drain(..total);

            match opcode {
                0x1 => {
                    return String::from_utf8(payload).map_err(|e| format!("ws text utf8: {e}"));
                }
                0x8 => return Err("CDP WebSocket closed by peer".into()),
                0x9 => {
                    let mut pong = Vec::new();
                    pong.push(0x8a);
                    let plen = payload.len().min(125);
                    pong.push(0x80 | (plen as u8));
                    let mask = [0x55u8, 0x66, 0x77, 0x88];
                    pong.extend_from_slice(&mask);
                    for (i, b) in payload.iter().take(plen).enumerate() {
                        pong.push(b ^ mask[i % 4]);
                    }
                    self.stream.write_all(&pong).ok();
                }
                0xA => {}
                _ => {}
            }
        }
    }

    fn pump(&mut self) -> Result<(), String> {
        let mut tmp = [0u8; 4096];
        let n = self
            .stream
            .read(&mut tmp)
            .map_err(|e| format!("ws read: {e}"))?;
        if n == 0 {
            return Err("ws read: eof".into());
        }
        self.read_buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    fn close(&mut self) {
        let frame = [0x88u8, 0x80, 0x01, 0x02, 0x03, 0x04];
        let _ = self.stream.write_all(&frame);
        let _ = self.stream.flush();
    }
}

fn parse_ws_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| format!("unsupported ws url (need ws://): {url}"))?;
    let (hostport, path) = rest
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((rest, "/".to_string()));
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let (host, suffix) = bracketed
            .split_once(']')
            .ok_or_else(|| format!("bad IPv6 host in {url}"))?;
        host.parse::<Ipv6Addr>().map_err(|_| format!("bad IPv6 host in {url}"))?;
        let port = if suffix.is_empty() {
            80
        } else {
            suffix.strip_prefix(':')
                .and_then(|value| value.parse::<u16>().ok())
                .ok_or_else(|| format!("bad port in {url}"))?
        };
        (host.to_string(), port)
    } else if let Some((h, p)) = hostport.split_once(':') {
        (
            h.to_string(),
            p.parse::<u16>().map_err(|_| format!("bad port in {url}"))?,
        )
    } else {
        (hostport.to_string(), 80u16)
    };
    Ok((host, port, path))
}

/// One chat bubble from the focused Bot transcript (DOM).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptMsg {
    pub role: String,
    pub text: String,
    pub is_activity: bool,
}

/// Snapshot of `.sand-message[data-role]` + activity marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSnapshot {
    pub messages: Vec<TranscriptMsg>,
    pub working: bool,
    pub replied_announce: bool,
    /// Latest activity / announce text after the last user bubble (for live status).
    pub activity_text: String,
    /// Bot sidebar agent currently focused (.sand-agent-item / chat header).
    /// Reconcile/mirror refuse to import when this disagrees with session botAgentId.
    pub focused_agent_id: Option<String>,
}

impl TranscriptSnapshot {
    pub fn from_json(v: &Value) -> Self {
        let mut messages = Vec::new();
        if let Some(arr) = v.get("messages").and_then(Value::as_array) {
            for item in arr {
                let role = item
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_activity = item
                    .get("isActivity")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if role.is_empty() {
                    continue;
                }
                messages.push(TranscriptMsg {
                    role,
                    text,
                    is_activity,
                });
            }
        }
        let working = v.get("working").and_then(Value::as_bool).unwrap_or(false);
        let replied_announce = v
            .get("repliedAnnounce")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let activity_text = v
            .get("activityText")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let focused_agent_id = v
            .get("focusedAgentId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self {
            messages,
            working,
            replied_announce,
            activity_text,
            focused_agent_id,
        }
    }
}

/// Assistant prose texts that appear **after** the last user bubble matching `user_marker`.
///
/// Activity marks (`sand-activity-mark`) are skipped. If the marker is not found, returns empty
/// (caller should keep polling until the Linger-originated user bubble shows up in Bot DOM).
pub fn assistant_texts_after_user(snapshot: &TranscriptSnapshot, user_marker: &str) -> Vec<String> {
    let marker = user_marker.trim();
    if marker.is_empty() {
        return Vec::new();
    }
    let mut last_user = None;
    for (i, m) in snapshot.messages.iter().enumerate() {
        if m.role == "user" && !m.is_activity {
            let t = m.text.trim();
            if t == marker || t.contains(marker) || (marker.contains(t) && !t.is_empty()) {
                last_user = Some(i);
            }
        }
    }
    let Some(user_idx) = last_user else {
        return Vec::new();
    };
    snapshot
        .messages
        .iter()
        .enumerate()
        .filter(|(i, m)| {
            *i > user_idx && m.role == "assistant" && !m.is_activity && !m.text.trim().is_empty()
        })
        .map(|(_, m)| m.text.trim().to_string())
        .collect()
}

/// Activity-mark texts after the last user bubble matching `user_marker`.
///
/// Used to surface「正在工作」/ tool progress in Linger while the turn is live.
/// Pure settle announces (已回复 / Done) are filtered out — those are not progress.
pub fn activity_texts_after_user(snapshot: &TranscriptSnapshot, user_marker: &str) -> Vec<String> {
    let marker = user_marker.trim();
    if marker.is_empty() {
        return Vec::new();
    }
    let mut last_user = None;
    for (i, m) in snapshot.messages.iter().enumerate() {
        if m.role == "user" && !m.is_activity {
            let t = m.text.trim();
            if t == marker || t.contains(marker) || (marker.contains(t) && !t.is_empty()) {
                last_user = Some(i);
            }
        }
    }
    let Some(user_idx) = last_user else {
        return Vec::new();
    };
    snapshot
        .messages
        .iter()
        .enumerate()
        .filter(|(i, m)| {
            *i > user_idx
                && m.is_activity
                && !m.text.trim().is_empty()
                && !is_settle_announce(m.text.trim())
        })
        .map(|(_, m)| m.text.trim().to_string())
        .collect()
}

fn is_settle_announce(text: &str) -> bool {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    t.contains("已回复")
        || t.contains("已完成")
        || lower.contains("replied")
        || lower == "done"
        || lower.starts_with("done ")
}

/// Whether the Bot turn looks finished for mirroring purposes.
///
/// `已回复` alone is **not** enough: Bot often emits a short assistant bubble +
/// announce while tools keep running (`正在工作` returns). Require an idle
/// debounce after the last progress with `working == false`.
pub fn mirror_turn_finished(
    working: bool,
    replied_announce: bool,
    mirrored_count: usize,
    idle_after_progress_ms: i64,
    idle_threshold_ms: i64,
) -> bool {
    mirror_turn_finished_with_settle(
        working,
        replied_announce,
        mirrored_count,
        idle_after_progress_ms,
        idle_threshold_ms,
        idle_threshold_ms,
    )
}

/// Like [`mirror_turn_finished`], but `announce_settle_ms` can be shorter than
/// the no-announce idle threshold.
pub fn mirror_turn_finished_with_settle(
    working: bool,
    replied_announce: bool,
    mirrored_count: usize,
    idle_after_progress_ms: i64,
    idle_threshold_ms: i64,
    announce_settle_ms: i64,
) -> bool {
    let _ = idle_threshold_ms; // retained for API/tests; idle-only no longer ends a turn
    if working {
        return false;
    }
    // HARD HOLD: tool-round gaps often clear `working` for several seconds without
    // 已回复. Finishing on idle alone flipped Linger to 等待回复 mid-turn.
    // Settle only after Bot's replied announce (or mirror timeout). Allow announce
    // settle even when mirrored_count==0 (fast ACK before any bubble imported).
    if replied_announce {
        return idle_after_progress_ms >= announce_settle_ms;
    }
    if mirrored_count == 0 {
        return false;
    }
    false
}

const TRANSCRIPT_JS: &str = r#"(() => {
  const msgs = [...document.querySelectorAll('.sand-message[data-role]')].map((el) => {
    const role = el.getAttribute('data-role') || '';
    const isActivity = el.classList.contains('sand-activity-mark');
    const prose = el.querySelector('.sand-message-prose');
    let text = '';
    if (prose) {
      text = (prose.innerText || '').trim();
    } else {
      text = (el.innerText || '').trim();
    }
    return { role, text, isActivity };
  });
  // Scope activity to AFTER the last user bubble so a prior turn's「已回复」
  // does not keep repliedAnnounce stuck true for the whole chat.
  let lastUser = -1;
  for (let i = 0; i < msgs.length; i++) {
    if (msgs[i].role === 'user' && !msgs[i].isActivity) lastUser = i;
  }
  const tail = lastUser >= 0 ? msgs.slice(lastUser + 1) : msgs.slice();
  const activityFromMsgs = tail.filter((m) => m.isActivity).map((m) => m.text).filter(Boolean);
  // Live polite announces may sit outside .sand-message; still OR in「正在工作」.
  const polite = [...document.querySelectorAll('.sand-announce-polite')]
    .map((el) => (el.innerText || '').trim())
    .filter(Boolean);
  const activity = activityFromMsgs.concat(polite);
  const working = activity.some((t) => /正在工作|Working/i.test(t));
  // 「已回复」only counts for THIS turn (tail), and never while still working.
  const repliedAnnounce = !working && activityFromMsgs.some((t) => /已回复|已完成|Replied|Done/i.test(t));
  const activityText = activityFromMsgs.length
    ? activityFromMsgs[activityFromMsgs.length - 1]
    : (polite.length ? polite[polite.length - 1] : '');
  let focusedAgentId = null;
  const headerName = ((document.querySelector('.sand-chat-header__name') || {}).innerText || '').trim();
  for (const el of document.querySelectorAll('.sand-agent-item[data-agent-id]')) {
    const id = el.getAttribute('data-agent-id') || '';
    if (!id) continue;
    const nameEl = el.querySelector('.sand-agent-item__name');
    const name = (nameEl ? nameEl.innerText : (el.getAttribute('aria-label') || '')).trim().split(',')[0].trim();
    const selected = el.getAttribute('tabindex') === '0'
      || el.getAttribute('aria-selected') === 'true'
      || el.getAttribute('aria-current') === 'true'
      || /selected|active|current/i.test(String(el.className || ''))
      || (!!headerName && name === headerName);
    if (selected) { focusedAgentId = id; break; }
  }
  return { messages: msgs, working, repliedAnnounce, activity: activityFromMsgs, activityText, focusedAgentId };
})()"#;

/// Read the focused Bot page transcript via CDP (one-shot connect).

/// One Bot agent row from the sidebar DOM (or roster cache).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAgentInfo {
    pub id: String,
    pub name: String,
    pub selected: bool,
}

const AGENTS_LIST_JS: &str = r#"(() => {
  const items = [...document.querySelectorAll('.sand-agent-item[data-agent-id]')].map((el) => {
    const id = el.getAttribute('data-agent-id') || '';
    const nameEl = el.querySelector('.sand-agent-item__name');
    const name = (nameEl ? nameEl.innerText : (el.getAttribute('aria-label') || '')).trim();
    const selected = el.getAttribute('tabindex') === '0'
      || el.getAttribute('aria-selected') === 'true'
      || el.getAttribute('aria-current') === 'true'
      || /selected|active|current/i.test(String(el.className || ''));
    return { id, name: name.split(',')[0].trim(), selected };
  }).filter((a) => a.id);
  const headerName = ((document.querySelector('.sand-chat-header__name') || {}).innerText || '').trim();
  // Header title identifies the open chat only when it matches a sidebar row.
  // A title that matches nothing must leave the sidebar selected flag alone,
  // otherwise the focus probe is null and a later import can cross wires.
  if (headerName && items.some((a) => a.name === headerName)) {
    for (const a of items) {
      a.selected = (a.name === headerName);
    }
  }
  return { agents: items, focusedName: headerName || null };
})()"#;

/// List agents from the live Bot sidebar via CDP.
pub fn cdp_list_agents() -> Result<Vec<BotAgentInfo>, String> {
    let port = cdp_port();
    with_page_session(port, |session| {
        let value = session.eval(AGENTS_LIST_JS)?;
        let mut out = Vec::new();
        if let Some(arr) = value.get("agents").and_then(Value::as_array) {
            for item in arr {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if id.is_empty() {
                    continue;
                }
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let selected = item
                    .get("selected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                out.push(BotAgentInfo {
                    id,
                    name: if name.is_empty() {
                        "Agent".into()
                    } else {
                        name
                    },
                    selected,
                });
            }
        }
        Ok(out)
    })
}

/// Currently focused Bot agent id from the sidebar DOM, if detectable.
pub fn cdp_focused_agent_id() -> Result<Option<String>, String> {
    let agents = cdp_list_agents()?;
    Ok(agents.into_iter().find(|a| a.selected).map(|a| a.id))
}

/// Click a Bot sidebar agent row so the chat focuses that agent.
pub fn cdp_focus_agent(agent_id: &str) -> Result<Value, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("agentId 为空".into());
    }
    // Escape for JS string literal
    let safe = id.replace('\\', "\\\\").replace('\'', "\\'");
    let _guard = cdp_ui_lock()
        .lock()
        .map_err(|_| "grok-bot cdp ui lock poisoned".to_string())?;
    let port = cdp_port();
    with_page_session(port, |session| {
        let expr = format!(
            r#"(() => {{
  const el = document.querySelector('.sand-agent-item[data-agent-id="{safe}"]');
  if (!el) return {{ ok: false, reason: 'not-found' }};
  el.click();
  return {{ ok: true, id: el.getAttribute('data-agent-id'), name: ((el.querySelector('.sand-agent-item__name')||{{}}).innerText||'').trim() }};
}})()"#
        );
        let clicked = session.eval(&expr)?;
        let ok = clicked.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            return Err(format!(
                "CDP 未找到 Agent 行: {}",
                clicked
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ));
        }
        // Give Bot a moment to switch transcript before subsequent type/send.
        std::thread::sleep(Duration::from_millis(400));
        Ok(json!({
            "ok": true,
            "mode": "focus-agent",
            "port": port,
            "clicked": clicked,
        }))
    })
}

pub fn cdp_transcript_snapshot() -> Result<TranscriptSnapshot, String> {
    let port = cdp_port();
    with_page_session(port, |session| {
        let value = session.eval(TRANSCRIPT_JS)?;
        Ok(TranscriptSnapshot::from_json(&value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_receipt(agent: &str) -> DesktopJournalReceipt {
        DesktopJournalReceipt {
            token: "test-send".into(), agent: agent.into(), expected: None, account: None, nonce: None, renderer: None,
        }
    }

    #[test]
    fn visible_journal_send_retries_only_its_own_nonce() {
        let receipt = test_receipt("agent-b");
        let expression = journal_send_page_js(&receipt, "test-delivery", "continue", &json!([]), true).unwrap();
        let with_image = journal_send_page_js(&receipt, "test-delivery", "continue",
            &json!([{"name":"same.png", "path":"fixture.png"}]), true).unwrap();
        let probe = desktop_journal_probe(&receipt);
        let arm = desktop_send_reservation(&receipt, "arm", "test-delivery", false);
        let script = format!("const expression = {};\nconst withImage = {};\nconst probe = {};\nconst arm = {};\n{}",
            json!(expression), json!(with_image), json!(probe), json!(arm), r#"
const assert = require('node:assert/strict');
const vm = require('node:vm');
async function fixture(mode) {
  let selected = mode === 'changed' ? 'agent-a' : 'agent-b';
  const image = mode === 'ambiguous-image';
  const old = { agentId: 'agent-b', input: { prompt: 'continue' }, nonce: 'old', failedAtMs: 1 };
  const records = [old];
  const calls = [];
  const context = {
    roster: { snapshots: { get: () => ({ agents: { rows: [{ id: 'agent-a' }, { id: 'agent-b' }] } }) } },
    selection: { readCurrentAgentId: () => selected },
    desktop: { stageAttachmentPath: async () => '/staged/reused-image.png' },
    sendJournal: {
      snapshots: { get: () => mode === 'not-ready' ? {} : ({ records }) },
      async sendPrompt({ agentId, prompt, attachments }) {
        calls.push(['send', agentId, prompt]);
        if (mode === 'success') return;
        if (mode === 'failed' || mode === 'ambiguous') {
          records.push({ ...old, nonce: 'new', failedAtMs: 2 });
        }
        if (image) records.push({ ...old, input: { prompt, attachments }, nonce: 'other-request', failedAtMs: 2 });
        if (mode === 'late') records.push({ agentId, input: {prompt}, nonce: 'new', phase: 'dispatching' });
        throw Object.assign(Error('gateway-transport-failed'), ['failed','late'].includes(mode) ? { nonce: 'new' } : {});
      },
      async resendFailed({ nonce }) { calls.push(['resend', nonce]); },
    },
  };
  const root = { __reactContainerFixture: { dependencies: { firstContext: { memoizedValue: context } } } };
  const page = vm.createContext({
    document: { querySelector: () => root },
    setTimeout: callback => callback(),
  });
  assert.equal(await vm.runInContext(arm, page), mode !== 'changed');
  const out = await vm.runInContext(image ? withImage : expression, page);
  if (mode === 'not-ready') {
    assert.equal(out.reason, 'journal-not-ready');
    assert.equal(out.nonce, undefined);
    assert.equal(await vm.runInContext(probe, page), false);
    assert.equal(await vm.runInContext("document[Symbol.for('linger.grokBot.desktopDelivery')]", page), undefined);
  }
  if (mode === 'late') {
    assert.equal(out.nonce, 'new');
    assert.equal(await vm.runInContext(probe, page), false);
    records[1].phase = 'accepted-awaiting-echo';
    assert.equal(await vm.runInContext(probe, page), true);
    records[1].agentId = 'agent-a';
    assert.equal(await vm.runInContext(probe, page), false);
  }
  return [out.ok, calls, selected];
}
(async () => {
  assert.deepEqual(await fixture('success'), [true, [['send','agent-b','continue']], 'agent-b']);
  assert.deepEqual(await fixture('failed'), [true, [['send','agent-b','continue'],['resend','new']], 'agent-b']);
  assert.deepEqual(await fixture('ambiguous'), [false, [['send','agent-b','continue']], 'agent-b']);
  assert.deepEqual(await fixture('ambiguous-image'), [false, [['send','agent-b','continue']], 'agent-b']);
  assert.deepEqual(await fixture('late'), [false, [['send','agent-b','continue']], 'agent-b']);
  assert.deepEqual(await fixture('lost'), [false, [['send','agent-b','continue']], 'agent-b']);
  assert.deepEqual(await fixture('changed'), [false, [], 'agent-a']);
  assert.deepEqual(await fixture('not-ready'), [false, [], 'agent-b']);
})().catch(error => { console.error(error); process.exitCode = 1; });
"#);
        let output = crate::commands::no_window_command("node").args(["-e", &script]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn default_port_is_9333() {
        assert_eq!(DEFAULT_CDP_PORT, 9333);
        assert!(cdp_unreachable_message(9333).contains("--remote-debugging-port=9333"));
        assert!(cdp_unreachable_message(9333).contains("CDP"));
    }

    #[test]
    fn interrupt_expression_targets_one_native_session_and_preserves_selection_on_errors() {
        // Execute the exact shipped expression against a React service fixture.
        // A forgotten sessionId would interrupt other runs on the same agent.
        let agent_id = "agent-\"quoted\"\nfixture";
        let native_session = "task-\"quoted\"\nfixture";
        let expression = interrupt_agent_page_js(agent_id, native_session, None).unwrap();
        let default_expression = interrupt_agent_page_js(agent_id, "", None).unwrap();
        let target = NativeStopRun { running: Some(true), turn: Some("original-turn".into()), nonce: Some("original-nonce".into()) };
        let scoped_expression = interrupt_agent_page_js(agent_id, native_session, Some(&target)).unwrap();
        let script = format!(r#"
const assert = require('node:assert/strict');
const expression = {expression};
const defaultExpression = {default_expression};
const scopedExpression = {scoped_expression};
const agentId = {agent};
const sessionId = {session};
async function run(source, scenario, identity) {{
  const calls = [];
  const row = {{ id: agentId, isRunningTurn: true, activeTurn: identity && {{sessionId, ...identity}} }};
  const ctx = {{
    selection: {{ readCurrentAgentId: () => 'other-focused-agent', select() {{ throw Error('must not select'); }} }},
    sendJournal: {{ sendPrompt() {{ throw Error('must not submit'); }} }},
    roster: {{ snapshots: {{ get: () => ({{ agents: {{ rows: scenario === 'missing' ? [] : [row] }} }}) }},
      async interruptAgentRun(args) {{
        calls.push(args);
        assert.deepEqual(Object.keys(args).sort(), ['agentId', 'sessionId']);
        assert.equal(args.agentId, agentId);
        if (scenario === 'throw') throw Error('fixture RPC rejected');
        if (scenario === 'invalid') return {{}};
        return scenario === 'idle' ? {{ hadActiveRun: false }} : {{ value: {{ hadActiveRun: true }} }};
      }}
    }}
  }};
  const root = {{ __reactContainerFixture: {{ dependencies: {{ firstContext: {{ memoizedValue: ctx }} }} }} }};
  global.document = {{ querySelector: () => root }};
  const result = await eval(source);
  return {{ calls, result }};
}}
(async () => {{
  for (const scenario of ['active', 'idle']) {{
    const {{ calls, result }} = await run(expression, scenario);
    assert.deepEqual(calls, [{{ agentId, sessionId }}]);
    assert.equal(result.ok, true);
    assert.equal(result.hadActiveRun, scenario !== 'idle');
    assert.equal(result.before, 'other-focused-agent');
    assert.equal(result.after, 'other-focused-agent');
    assert.equal(result.switched, false);
  }}
  const defaultRun = await run(defaultExpression, 'active');
  assert.deepEqual(defaultRun.calls, [{{ agentId, sessionId: '' }}], 'default transcript must still send the sessionId property');
  const missing = await run(expression, 'missing');
  assert.equal(missing.calls.length, 0);
  assert.equal(missing.result.reason, 'agent-not-in-current-roster');
  const failed = await run(expression, 'throw');
  assert.equal(failed.result.ok, false);
  assert.equal(failed.result.reason, 'interrupt-failed');
  assert.equal(failed.result.error, 'fixture RPC rejected');
  const invalid = await run(expression, 'invalid');
  assert.equal(invalid.result.ok, false);
  assert.equal(invalid.result.reason, 'invalid-interrupt-result');
  for (const identity of [{{id:'original-turn'}}, {{nonce:'original-nonce'}}]) {{
    const partial = await run(scopedExpression, 'active', identity);
    assert.deepEqual(partial.calls, [{{agentId, sessionId}}]);
    assert.equal(partial.result.hadActiveRun, true);
  }}
  for (const identity of [{{id:'original-turn', nonce:'successor-nonce'}}, {{id:'successor-turn', nonce:'original-nonce'}}]) {{
    const conflict = await run(scopedExpression, 'active', identity);
    assert.deepEqual(conflict.calls, []);
    assert.equal(conflict.result.stopOutcome, 'replaced');
  }}
  const unidentified = await run(scopedExpression, 'active', {{}});
  assert.deepEqual(unidentified.calls, []);
  assert.equal(unidentified.result.reason, 'original-turn-unconfirmed');
}})().catch(error => {{ console.error(error); process.exitCode = 1; }});
"#,
            expression = serde_json::to_string(&expression).unwrap(),
            default_expression = serde_json::to_string(&default_expression).unwrap(),
            scoped_expression = serde_json::to_string(&scoped_expression).unwrap(),
            agent = serde_json::to_string(agent_id).unwrap(),
            session = serde_json::to_string(native_session).unwrap(),
        );
        let result = crate::commands::no_window_command("node").args(["-e", &script]).output().expect("Node ACP/CDP test runtime");
        assert!(result.status.success(), "interrupt expression failed: {}", String::from_utf8_lossy(&result.stderr));
    }

    #[test]
    fn pick_prefers_grok_titled_page() {
        let targets = vec![
            CdpTarget {
                id: "1".into(),
                title: "Other".into(),
                url: "file:///x/index.html".into(),
                ws_url: "ws://127.0.0.1:9333/devtools/page/1".into(),
            },
            CdpTarget {
                id: "2".into(),
                title: "Grok Bot".into(),
                url: "file:///app.asar/dist/renderer/index.html".into(),
                ws_url: "ws://127.0.0.1:9333/devtools/page/2".into(),
            },
        ];
        let picked = pick_grok_bot_page(&targets).unwrap();
        assert_eq!(picked.id, "2");
    }

    #[test]
    fn parse_ws_url_localhost() {
        let (h, p, path) = parse_ws_url("ws://127.0.0.1:9333/devtools/page/ABC").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 9333);
        assert_eq!(path, "/devtools/page/ABC");
    }

    #[test]
    fn parse_ws_url_ipv6_loopback() {
        assert_eq!(
            parse_ws_url("ws://[::1]:9334/devtools/page/ABC").unwrap(),
            ("::1".into(), 9334, "/devtools/page/ABC".into())
        );
        assert_eq!(parse_ws_url("ws://[::1]/").unwrap(), ("::1".into(), 80, "/".into()));
        for url in ["ws://[::1", "ws://[bad]:9334/", "ws://[::1]extra/", "ws://[::1]:no/"] {
            assert!(parse_ws_url(url).is_err(), "accepted invalid URL: {url}");
        }
    }

    fn assert_loopback_discovery_and_websocket(ip: std::net::IpAddr, advertise_ipv4: bool) {
        let listener = std::net::TcpListener::bind((ip, 0)).expect("loopback listener");
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            for websocket in [false, true] {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(std::time::Instant::now() < deadline, "CDP client did not connect");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("accept: {error}"),
                    }
                };
                // Windows accepted sockets inherit the nonblocking listener
                // flag; read_exact below needs blocking I/O with its timeout.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                    assert!(request.len() < 8192);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.contains(&format!("\r\nHost: {address}\r\n")), "{request}");
                if websocket {
                    assert!(request.starts_with("GET /devtools/page/loopback HTTP/1.1\r\n"));
                    assert!(request.contains("Upgrade: websocket\r\n"));
                    stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
                } else {
                    assert!(request.starts_with("GET /json/list HTTP/1.1\r\n"));
                    let advertised = if advertise_ipv4 {
                        SocketAddr::from((Ipv4Addr::LOCALHOST, address.port()))
                    } else {
                        address
                    };
                    let body = json!([{
                        "type": "page", "id": "loopback", "title": "ChatGPT", "url": "app://-/index.html",
                        "webSocketDebuggerUrl": format!("ws://{advertised}/devtools/page/loopback")
                    }]).to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            }
        });
        let targets = list_page_targets(address.port()).expect("CDP discovery");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].id, "loopback");
        let _session = CdpSession::connect(&targets[0].ws_url).expect("CDP websocket");
        server.join().unwrap();
    }

    #[test]
    fn ipv4_loopback_discovery_and_websocket() {
        assert_loopback_discovery_and_websocket(Ipv4Addr::LOCALHOST.into(), false);
    }

    #[test]
    fn ipv6_only_loopback_discovery_and_websocket() {
        assert_loopback_discovery_and_websocket(Ipv6Addr::LOCALHOST.into(), false);
    }

    #[test]
    fn ipv6_only_endpoint_with_ipv4_websocket_url() {
        assert_loopback_discovery_and_websocket(Ipv6Addr::LOCALHOST.into(), true);
    }

    #[test]
    fn selected_agent_match_requires_want_id() {
        let list = json!({
            "focusedName": "goofish",
            "agents": [
                {"id": "linger-id", "name": "Linger", "selected": false},
                {"id": "goofish-id", "name": "goofish", "selected": true}
            ]
        });
        let (got, ok) = selected_agent_match(&list, "goofish-id");
        assert!(ok, "goofish should match");
        assert_eq!(got.as_deref(), Some("goofish-id"));
        let (got2, ok2) = selected_agent_match(&list, "linger-id");
        assert!(!ok2, "linger must not match while goofish focused");
        assert_eq!(got2.as_deref(), Some("goofish-id"));
        let list_empty = json!({ "focusedName": null, "agents": [] });
        let (got3, ok3) = selected_agent_match(&list_empty, "x");
        assert!(!ok3);
        assert!(got3.is_none());
    }

    #[test]
    fn send_aria_is_zh_send_message() {
        assert_eq!(SEND_ARIA, "发送消息");
    }

    #[test]
    fn transcript_from_json_and_assistant_after_user() {
        let v = json!({
            "messages": [
                {"role": "user", "text": "hi", "isActivity": false},
                {"role": "assistant", "text": "old", "isActivity": false},
                {"role": "user", "text": "ping-marker", "isActivity": false},
                {"role": "assistant", "text": "working…", "isActivity": true},
                {"role": "assistant", "text": "hello back", "isActivity": false},
                {"role": "assistant", "text": "more", "isActivity": false}
            ],
            "working": true,
            "repliedAnnounce": false
        });
        let snap = TranscriptSnapshot::from_json(&v);
        assert!(snap.working);
        assert!(!snap.replied_announce);
        let after = assistant_texts_after_user(&snap, "ping-marker");
        assert_eq!(after, vec!["hello back".to_string(), "more".to_string()]);
        assert!(assistant_texts_after_user(&snap, "missing").is_empty());
    }

    #[test]
    fn mirror_turn_finished_needs_progress_and_idle_or_announce() {
        assert!(!mirror_turn_finished(true, true, 2, 99999, 3000));
        assert!(!mirror_turn_finished(false, false, 0, 99999, 3000));
        // 已回复 alone must NOT settle immediately — wait for idle debounce.
        assert!(!mirror_turn_finished(false, true, 1, 0, 3000));
        assert!(!mirror_turn_finished(false, true, 1, 1000, 3000));
        assert!(mirror_turn_finished(false, true, 1, 3000, 3000));
        assert!(!mirror_turn_finished(false, false, 1, 1000, 3000));
        // Idle gaps without 已回复 must NOT end the turn (multi-step / tool rounds).
        assert!(!mirror_turn_finished(false, false, 1, 3000, 3000));
        assert!(!mirror_turn_finished(false, false, 1, 99999, 3000));
        assert!(mirror_turn_finished_with_settle(
            false, true, 1, 2000, 4500, 2000
        ));
        assert!(!mirror_turn_finished_with_settle(
            false, true, 1, 1000, 4500, 2000
        ));
        // Fast ACK: 已回复 with zero mirrored bubbles may still settle.
        assert!(mirror_turn_finished_with_settle(
            false, true, 0, 2000, 4500, 2000
        ));
    }

    #[test]
    fn activity_texts_skip_settle_announce() {
        let v = json!({
            "messages": [
                {"role": "user", "text": "go", "isActivity": false},
                {"role": "assistant", "text": "正在工作", "isActivity": true},
                {"role": "assistant", "text": "跑测试", "isActivity": true},
                {"role": "assistant", "text": "已回复", "isActivity": true},
                {"role": "assistant", "text": "done text", "isActivity": false}
            ],
            "working": false,
            "repliedAnnounce": true,
            "activityText": "已回复"
        });
        let snap = TranscriptSnapshot::from_json(&v);
        assert_eq!(snap.activity_text, "已回复");
        assert_eq!(
            activity_texts_after_user(&snap, "go"),
            vec!["正在工作".to_string(), "跑测试".to_string()]
        );
    }

    #[test]
    fn silent_send_js_calls_send_prompt_without_selecting() {
        let receipt = test_receipt("agent-1");
        let expr = journal_send_page_js(&receipt, "delivery", "say \"hi\"\n", &json!([]), false).unwrap();
        assert!(expr.contains("sendJournal.sendPrompt"));
        assert!(expr.contains("lingerTransientSendError"));
        assert!(expr.contains("reconcileWithHost"));
        assert!(expr.contains("resendFailed"));
        assert!(expr.contains("gateway-command-failed"));
        assert!(expr.contains("gateway sendprompt failed"));
        assert!(expr.contains("status === 409"));
        assert!(expr.contains("status >= 500"));
        assert!(expr.contains("attachment-commit-failed"));
        let recover = desktop_gateway_recover_js(&receipt, "delivery", "say \"hi\"\n").unwrap();
        assert!(recover.contains("resendFailed"));
        assert!(recover.contains("reconcileWithHost"));
        assert!(!recover.contains(".select("));
        assert!(!recover.contains("openAgent"));
        assert!(expr.contains("stageAttachmentFile"));
        assert!(expr.contains("stageAttachmentPath"));
        assert!(expr.contains("new Blob"));
        assert!(expr.contains("say \\\"hi\\\"\\n"));
        assert!(!expr.contains(".select("));
        assert!(!expr.contains("selectSession"));
        assert!(!expr.contains("setViewingAgent"));
        assert!(!expr.contains("ingestFocusAgent"));
        assert!(!expr.contains("openAgent"));
        // The page port cannot clear the lock pause. These calls either miss
        // the coordinator main-data handler or restart it and reapply the lock.
        assert!(!expr.contains("setGatewayPaused"));
        assert!(!expr.contains("forceReconnectGateway"));
        assert!(!expr.contains("setComputerViewOpen"));
        let agent = js_lit("agent-1").unwrap();
        let transcript =
            silent_page_expr(&format!("const agentId = {agent};\n{SILENT_TRANSCRIPT_JS}"));
        assert!(transcript.contains("snapshotsFor"));
        assert!(transcript.contains("prefetch"));
        assert!(!transcript.contains(".select("));
        assert!(!transcript.contains("setViewingAgent"));
    }

    #[test]
    fn silent_image_send_stages_a_file_and_does_not_select_the_agent() {
        let receipt = test_receipt("agent-1");
        assert!(cdp_silent_send(&receipt, "delivery", "  ", &[], || Ok(()))
            .unwrap_err()
            .into_message()
            .contains("空消息"));
        let bad = OutboundImage {
            name: "x.png".into(),
            mime: "image/png".into(),
            data_base64: "!!!!".into(),
        };
        assert!(write_silent_image_files(&[bad]).is_err());
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let image = OutboundImage {
            name: "dot.png".into(),
            mime: "image/png".into(),
            data_base64: png.into(),
        };
        let staged = write_silent_image_files(&[image.clone()]).unwrap();
        assert_eq!(staged[0].name, "dot.png");
        assert!(std::path::Path::new(&staged[0].path).is_file());
        let slash = OutboundImage {
            name: "C:\\fakepath\\相册\\shot.JPG".into(),
            mime: "image/jpeg".into(),
            data_base64: png.into(),
        };
        assert_eq!(silent_image_filename(&slash), "shot.JPG");
        let bare = OutboundImage {
            name: "照片".into(),
            mime: "image/png".into(),
            data_base64: png.into(),
        };
        assert_eq!(silent_image_filename(&bare), "照片.png");
        let attachments = silent_send_attachments(&staged, &[image]);
        assert_eq!(attachments[0]["mime"], "image/png");
        assert!(attachments[0]["data"]
            .as_str()
            .unwrap()
            .starts_with("iVBOR"));
        let expr = journal_send_page_js(&receipt, "delivery", "", &attachments, false).unwrap();
        assert!(expr.contains("stageAttachmentFile"));
        assert!(expr.contains("new Blob"));
        assert!(expr.contains("stageAttachmentPath"));
        assert!(expr.contains("no-stage-attachment"));
        assert!(expr.contains("sendJournal.sendPrompt"));
        assert!(expr.contains("dot.png"));
        assert!(expr.contains("iVBOR"));
        assert!(!expr.contains(".select("));
        assert!(!expr.contains("selectSession"));
        assert!(!expr.contains("setViewingAgent"));
        assert!(!expr.contains("ingestFocusAgent"));
        assert!(!expr.contains("openAgent"));
        for file in &staged {
            let _ = std::fs::remove_file(&file.path);
        }
    }
}
