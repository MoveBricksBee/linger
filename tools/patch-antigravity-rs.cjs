const fs = require('fs');

const p = 'C:/lcc/workspace/empty/linger/src-tauri/src/platforms/antigravity_desktop.rs';
let code = fs.readFileSync(p, 'utf8');

const regexSubmit = /pub fn submit\([\s\S]*?Err\(format!\("Antigravity 输入注入失败: \{reason\}"\)\)\s*\}\s*\}/;

const newSubmit = `pub fn submit(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    if transport_blocked() {
        return Err("Antigravity 传输已关闭".into());
    }

    // 1. 如果有活跃等待，直接投递等待闭环
    if !wait.pending_request_ids(session_id).is_empty() {
        return crate::commands::resolve_and_append(store, wait, session_id, text, images);
    }

    // 2. 无活跃等待时，走 CDP DOM 注入派发
    let port = cdp_port();
    if !port_open(port) {
        return Err(format!("Antigravity 调试端口 127.0.0.1:{port} 未开启，请确认主窗口已打开"));
    }

    let full_text = if images.is_empty() {
        text
    } else {
        super::grok::materialize_tool_images(
            store.session_workspace(session_id).as_deref(),
            &text,
            &images,
        )
        .ok_or_else(|| "图片收成附件失败".to_string())?
    };

    let targets = super::grok_bot_cdp::list_page_targets(port)?;
    let page = targets
        .iter()
        .find(|t| t.url.contains("/c/"))
        .or_else(|| targets.first())
        .ok_or_else(|| "Antigravity CDP 调试端口上未找到活动页面，请先打开主窗口".to_string())?;

    let mut session = super::grok_bot_cdp::CdpSession::connect(&page.ws_url)?;

    // 3. 检查是否需要切换到目标会话
    if let Some(conv_id) = conversation_id_from_linger(session_id) {
        let nav_expr = format!(
            r#"(() => {{
                const target = {conv_id:?};
                if (location.href.includes(target)) return {{ switched: false }};
                const link = document.querySelector(\`a[href*="\${{target}}"]\`);
                if (link) {{ link.click(); return {{ switched: true }}; }}
                location.href = \`/c/\${{target}}\`;
                return {{ switched: true }};
            }})()"#
        );
        if let Ok(nav_res) = session.eval(&nav_expr) {
            if nav_res.get("switched").and_then(Value::as_bool) == Some(true) {
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }

    // 4. 聚焦输入框
    let focus_expr = r#"(() => {
        const input = document.querySelector('div[contenteditable="true"]');
        if (!input) return false;
        input.focus();
        return true;
    })()"#;
    let focused = session.eval(focus_expr)?;
    if focused.as_bool() != Some(true) {
        return Err("未找到 Antigravity 提示输入框".into());
    }

    // 5. 清空现有内容 (Ctrl+A -> Backspace)
    let _ = session.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyDown", "modifiers": 2, "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65 }),
    );
    let _ = session.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "modifiers": 2, "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65 }),
    );
    let _ = session.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8 }),
    );
    let _ = session.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8 }),
    );

    // 6. 输入文字 (CDP insertText 原生注入 Lexical)
    session.call(
        "Input.insertText",
        json!({ "text": full_text }),
    )?;
    std::thread::sleep(Duration::from_millis(150));

    // 7. 点击发送按钮或派发 Enter
    let click_expr = r#"(() => {
        const send = document.querySelector('button[data-tooltip-id*="input-send-button"]')
            || document.querySelector('[class*="input-footer"] button:last-child');
        if (send && !send.disabled) {
            send.click();
            return { clicked: true };
        }
        return { clicked: false };
    })()"#;
    let clicked = session.eval(click_expr).unwrap_or(Value::Null);
    if clicked.get("clicked").and_then(Value::as_bool) != Some(true) {
        let _ = session.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        );
        let _ = session.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        );
    }

    wait.start_replying_from_user(session_id, session_id);
    let _ = store.op_append_message(session_id, "user".into(), full_text, true);
    crate::bridge::request_state_push();
    Ok(Value::Bool(true))
}`;

code = code.replace(regexSubmit, newSubmit);

// In create_session, also click new conversation button if window is open
const oldCreate = `    let _ = store.op_set_provisional_title(&linger_id, title.to_string());
    store.mutate_sessions(|sessions| {`;

const newCreate = `    let _ = store.op_set_provisional_title(&linger_id, title.to_string());
    let port = cdp_port();
    if port_open(port) {
        let expr = r#"(() => {
            const btn = document.querySelector('a[href="/"]') || document.querySelector('button[aria-label="New Conversation"]');
            if (btn) { btn.click(); return true; }
            return false;
        })()"#;
        let _ = eval_page(port, expr);
    }
    store.mutate_sessions(|sessions| {`;

if (code.includes(oldCreate)) {
  code = code.replace(oldCreate, newCreate);
  console.log('create_session patched with new conversation button click.');
}

fs.writeFileSync(p, code, 'utf8');
console.log('antigravity_desktop.rs patched successfully.');
