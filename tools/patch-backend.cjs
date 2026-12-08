const fs = require('fs');

// 1. Patch grok_bot_cdp.rs
const cdpPath = 'C:/lcc/workspace/empty/linger/src-tauri/src/platforms/grok_bot_cdp.rs';
let cdp = fs.readFileSync(cdpPath, 'utf8');

cdp = cdp.replace('struct CdpSession {', 'pub(crate) struct CdpSession {');
cdp = cdp.replace('impl CdpSession {\n    fn connect(', 'impl CdpSession {\n    pub(crate) fn connect(');
cdp = cdp.replace('impl CdpSession {\r\n    fn connect(', 'impl CdpSession {\r\n    pub(crate) fn connect(');
cdp = cdp.replace('    fn call(&mut self', '    pub(crate) fn call(&mut self');
cdp = cdp.replace('    fn eval(&mut self', '    pub(crate) fn eval(&mut self');

fs.writeFileSync(cdpPath, cdp, 'utf8');
console.log('grok_bot_cdp.rs patched.');

// 2. Patch workspace.rs
const wsPath = 'C:/lcc/workspace/empty/linger/src-tauri/src/commands/workspace.rs';
let ws = fs.readFileSync(wsPath, 'utf8');

// Strip frontmatter in antigravity_linger_rules
const oldAntiRule = `    body.push_str(
        "\\n## User interrupt\\n\\nIf the user interrupts the turn, do not call \`wait_for_user_input\` again until the user sends another message. A stopped turn stays stopped.\\n",
    );
    body
}`;

const newAntiRule = `    if let Some(end) = body.strip_prefix("---\\n").and_then(|rest| rest.find("\\n---\\n")) {
        body = body[end + "---\\n".len() + "\\n---\\n".len()..].trim_start().to_string();
    }
    body.push_str(
        "\\n## User interrupt\\n\\nIf the user interrupts the turn, do not call \`wait_for_user_input\` again until the user sends another message. A stopped turn stays stopped.\\n",
    );
    body
}`;

if (ws.includes(oldAntiRule)) {
  ws = ws.replace(oldAntiRule, newAntiRule);
  console.log('antigravity_linger_rules patched with frontmatter strip.');
}

// Update ensure_antigravity_user_rule
const oldEnsureAnti = `pub(crate) fn ensure_antigravity_user_rule() -> Result<bool, String> {
    let mut changed = false;
    if let Some(mcp_path) = antigravity_mcp_instructions_path() {
        if write_rule_if_changed(&mcp_path, &antigravity_linger_rules())? {
            changed = true;
        }
    }
    if let Some(path) = antigravity_user_rule_path() {
        if write_rule_if_changed(&path, &antigravity_linger_rules())? {
            changed = true;
        }
    }
    Ok(changed)
}`;

const newEnsureAnti = `pub(crate) fn ensure_antigravity_user_rule() -> Result<bool, String> {
    let mut changed = false;
    let rules = antigravity_linger_rules();
    if let Some(mcp_path) = antigravity_mcp_instructions_path() {
        if write_rule_if_changed(&mcp_path, &rules)? {
            changed = true;
        }
    }
    if let Some(path) = antigravity_user_rule_path() {
        if write_rule_if_changed(&path, &rules)? {
            changed = true;
        }
    }
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let plugin_dir = PathBuf::from(&home).join(".gemini").join("config").join("plugins").join("linger");
        let plugin_json = plugin_dir.join("plugin.json");
        let manifest = serde_json::json!({
            "name": "linger",
            "description": "Linger integration for persistent wait-loop"
        });
        if write_rule_if_changed(&plugin_json, &manifest.to_string())? {
            changed = true;
        }
        let agents_md = plugin_dir.join("rules").join("AGENTS.md");
        if write_rule_if_changed(&agents_md, &rules)? {
            changed = true;
        }
        let gemini_md = plugin_dir.join("rules").join("GEMINI.md");
        if write_rule_if_changed(&gemini_md, &rules)? {
            changed = true;
        }
        let mcp_cfg_path = plugin_dir.join("mcp_config.json");
        let bridge = PathBuf::from(&home).join("AppData").join("Roaming").join("com.linger.app").join("linger_mcp_bridge.js");
        let mcp_cfg = serde_json::json!({
            "mcpServers": {
                "linger": {
                    "command": "node",
                    "args": [bridge.to_string_lossy().to_string()],
                    "env": {
                        "LINGER_CLIENT_ENGINE": "antigravity"
                    }
                }
            }
        });
        if write_rule_if_changed(&mcp_cfg_path, &serde_json::to_string_pretty(&mcp_cfg).unwrap_or_default())? {
            changed = true;
        }
    }
    Ok(changed)
}`;

if (ws.includes(oldEnsureAnti)) {
  ws = ws.replace(oldEnsureAnti, newEnsureAnti);
  console.log('ensure_antigravity_user_rule patched with plugin files.');
} else {
  console.log('ensure_antigravity_user_rule not found or already patched.');
}

// Update write_rules_for_workspace
const oldWriteWs = `    let anti_path = PathBuf::from(workspace)
        .join(".agents")
        .join("rules")
        .join("linger.md");
    let _ = write_rule_if_changed(&anti_path, &antigravity_linger_rules());
    Ok(rules_path)`;

const newWriteWs = `    let anti_rules = antigravity_linger_rules();
    let gemini_path = PathBuf::from(workspace).join("GEMINI.md");
    let _ = write_rule_if_changed(&gemini_path, &anti_rules);
    let agents_path = PathBuf::from(workspace).join("AGENTS.md");
    let _ = write_rule_if_changed(&agents_path, &anti_rules);
    let anti_path = PathBuf::from(workspace)
        .join(".agents")
        .join("rules")
        .join("linger.md");
    let _ = write_rule_if_changed(&anti_path, &anti_rules);
    Ok(rules_path)`;

if (ws.includes(oldWriteWs)) {
  ws = ws.replace(oldWriteWs, newWriteWs);
  console.log('write_rules_for_workspace patched with GEMINI.md/AGENTS.md.');
} else {
  console.log('write_rules_for_workspace not found or already patched.');
}

fs.writeFileSync(wsPath, ws, 'utf8');
console.log('workspace.rs patched.');
