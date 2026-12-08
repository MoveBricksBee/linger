const fs = require('fs');

const wsPath = 'C:/lcc/workspace/empty/linger/src-tauri/src/commands/workspace.rs';
let ws = fs.readFileSync(wsPath, 'utf8');

// Replace ensure_antigravity_user_rule using regex
const regexEnsure = /pub\(crate\) fn ensure_antigravity_user_rule\(\) -> Result<bool, String> \{[\s\S]*?Ok\(changed\)\s*\}/;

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

ws = ws.replace(regexEnsure, newEnsureAnti);

// Replace write_rules_for_workspace anti_path
const regexWriteWs = /let anti_path = PathBuf::from\(workspace\)[\s\S]*?write_rule_if_changed\(&anti_path, &antigravity_linger_rules\(\)\);[\s\S]*?Ok\(rules_path\)/;

const newWriteWs = `let anti_rules = antigravity_linger_rules();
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

ws = ws.replace(regexWriteWs, newWriteWs);

fs.writeFileSync(wsPath, ws, 'utf8');
console.log('workspace.rs regex patched successfully.');
