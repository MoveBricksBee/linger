//! 与 Linger 抢同一功能的 wait 循环 MCP / 规则。
//!
//! 「同一功能」= 强制 Agent 每轮调用某条 wait 工具、把回复送进桌面侧栏。
//! mysql / chrome-devtools / BajieAsk / tc-chat 第一档不算。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

pub const PEER_WAIT_SERVER_KEYS: &[&str] = &[(crate::legacy_compat::PEER_NAME), "cursor-exten", "user-cursor-exten"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRef {
    pub kind: String,
    pub name: String,
    pub path: String,
}

impl PeerRef {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "name": self.name,
            "path": self.path,
        })
    }
}

pub fn default_mcp_json_path() -> PathBuf {
    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cursor").join("mcp.json")
}

pub fn is_peer_wait_server(name: &str) -> bool {
    PEER_WAIT_SERVER_KEYS
        .iter()
        .any(|key| name.eq_ignore_ascii_case(key))
}

pub fn list_peer_wait_servers(servers: &Map<String, Value>) -> Vec<String> {
    let mut names: Vec<String> = servers
        .keys()
        .filter(|name| is_peer_wait_server(name))
        .cloned()
        .collect();
    names.sort();
    names
}

pub fn is_active_rule_file(name: &str) -> bool {
    name.ends_with(".mdc") && !name.eq_ignore_ascii_case("linger.mdc")
}

pub fn is_peer_wait_rule(name: &str, content: &str) -> bool {
    if !is_active_rule_file(name) {
        return false;
    }
    if name.eq_ignore_ascii_case((crate::legacy_compat::PEER_RULE_NAME)) {
        return true;
    }
    if content.contains("wait_for_user_input_exten") {
        return true;
    }
    content.contains("wait_for_user_input") && content.contains((crate::legacy_compat::PEER_RULE_MARKER))
}

pub fn scan_peer_servers(mcp_json: &Path) -> Vec<PeerRef> {
    let Ok(raw) = fs::read_to_string(mcp_json) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(servers) = value.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let path = mcp_json.to_string_lossy().replace('\\', "/");
    list_peer_wait_servers(servers)
        .into_iter()
        .map(|name| PeerRef {
            kind: "mcp".into(),
            name,
            path: path.clone(),
        })
        .collect()
}

pub fn scan_peer_rules(workspace: &Path) -> Vec<PeerRef> {
    let rules_dir = workspace.join(".cursor").join("rules");
    let Ok(entries) = fs::read_dir(&rules_dir) else {
        return Vec::new();
    };
    let mut peers = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let content = fs::read_to_string(&path).unwrap_or_default();
        if !is_peer_wait_rule(&name, &content) {
            continue;
        }
        peers.push(PeerRef {
            kind: "rule".into(),
            name,
            path: path.to_string_lossy().replace('\\', "/"),
        });
    }
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    peers
}

pub fn collect_peers(workspace: Option<&Path>, mcp_json: Option<&Path>) -> Vec<PeerRef> {
    let mut peers = Vec::new();
    if let Some(workspace) = workspace {
        peers.extend(scan_peer_rules(workspace));
    }
    if let Some(mcp_json) = mcp_json {
        peers.extend(scan_peer_servers(mcp_json));
    }
    peers
}

pub fn disable_peer_rules(workspace: &Path) -> Result<Vec<String>, String> {
    let rules_dir = workspace.join(".cursor").join("rules");
    if !rules_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut disabled = Vec::new();
    let entries =
        fs::read_dir(&rules_dir).map_err(|e| format!("read {}: {e}", rules_dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let content = fs::read_to_string(&path).unwrap_or_default();
        if !is_peer_wait_rule(&name, &content) {
            continue;
        }
        let off_path = path.with_extension("mdc.off");
        let disabled_alias = path.with_file_name(format!("{name}.disabled"));
        if off_path.exists() || disabled_alias.exists() {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
        } else {
            fs::rename(&path, &off_path)
                .map_err(|e| format!("rename {} -> {}: {e}", path.display(), off_path.display()))?;
        }
        disabled.push(name);
    }
    disabled.sort();
    Ok(disabled)
}

pub fn remove_peer_servers_file(mcp_json: &Path) -> Result<Vec<String>, String> {
    if !mcp_json.exists() {
        return Ok(Vec::new());
    }
    let raw =
        fs::read_to_string(mcp_json).map_err(|e| format!("read {}: {e}", mcp_json.display()))?;
    let mut value: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", mcp_json.display()))?;
    let removed = remove_peer_servers_value(&mut value);
    if removed.is_empty() {
        return Ok(removed);
    }
    let mut body = serde_json::to_string_pretty(&value)
        .map_err(|e| format!("serialize {}: {e}", mcp_json.display()))?;
    body.push('\n');
    fs::write(mcp_json, body).map_err(|e| format!("write {}: {e}", mcp_json.display()))?;
    Ok(removed)
}

pub fn remove_peer_servers_value(config: &mut Value) -> Vec<String> {
    let Some(servers) = config.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Vec::new();
    };
    let keys = list_peer_wait_servers(servers);
    for key in &keys {
        servers.remove(key);
    }
    keys
}

pub fn leftover_note(removed: &[String]) -> String {
    if removed.is_empty() {
        "请到 Cursor 的 MCP 面板确认没有同功能 wait 扩展残留，并把 linger 关开一次。".into()
    } else {
        format!(
            "已从 mcp.json 移除 {}。若 Cursor 仍列出这些服务，到 MCP 面板关掉，并把 linger 关开一次。",
            removed.join("、")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_servers() -> Map<String, Value> {
        json!({
            "linger": { "command": "node" },
            "cursor-exten": { "command": "node" },
            (crate::legacy_compat::PEER_NAME): { "command": "node" },
            "mysql-hellome": { "command": "node" },
            "chrome-devtools": { "command": "node" }
        })
        .as_object()
        .cloned()
        .unwrap()
    }

    #[test]
    fn peer_servers_hit_whitelist_only() {
        let peers = list_peer_wait_servers(&sample_servers());
        assert_eq!(peers, vec!["cursor-exten".to_string(), (crate::legacy_compat::PEER_NAME).to_string()]);
        assert!(!is_peer_wait_server("linger"));
        assert!(!is_peer_wait_server("mysql-hellome"));
        assert!(is_peer_wait_server("user-cursor-exten"));
    }

    #[test]
    fn bajie_and_tc_rules_are_not_peers() {
        assert!(!is_peer_wait_rule(
            "BajieAsk.mdc",
            "每次回复后 reply_message + wait_message"
        ));
        assert!(!is_peer_wait_rule(
            "tc-chat.mdc",
            "每轮最后一个工具调用必须是 wait_message"
        ));
        assert!(!is_peer_wait_rule("linger.mdc", "wait_for_user_input"));
        assert!(!is_peer_wait_rule((concat!("p", "chat.mdc.off")), "wait_for_user_input"));
        assert!(!is_peer_wait_rule(
            (concat!("p", "chat.mdc.disabled")),
            "wait_for_user_input"
        ));
    }

    #[test]
    fn legacy_peer_rule_and_exten_content_are_peers() {
        assert!(is_peer_wait_rule((crate::legacy_compat::PEER_RULE_NAME), "# unused"));
        assert!(is_peer_wait_rule(
            "custom.mdc",
            "call wait_for_user_input_exten every turn"
        ));
        assert!(is_peer_wait_rule(
            "legacy.mdc",
            (concat!("utilize the `wait_for_user_input` tool (provided by the `p", "chat` server)"))
        ));
    }

    #[test]
    fn scan_fixture_reports_only_cursor_exten() {
        let dir = std::env::temp_dir().join(format!(
            "linger-peer-scan-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mcp = dir.join("mcp.json");
        fs::write(
            &mcp,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "linger": { "command": "node" },
                    "cursor-exten": { "command": "node" },
                    "mysql-hellome": { "command": "node" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let peers = scan_peer_servers(&mcp);
        assert_eq!(peers.len(), 1, "{peers:?}");
        assert_eq!(peers[0].kind, "mcp");
        assert_eq!(peers[0].name, "cursor-exten");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_peer_servers_keeps_mysql() {
        let mut config = json!({
            "mcpServers": {
                "linger": { "command": "node" },
                "cursor-exten": { "command": "npx" },
                "mysql-hellome": { "command": "node" },
                (crate::legacy_compat::PEER_NAME): { "command": "node" }
            },
            "other": true
        });
        let removed = remove_peer_servers_value(&mut config);
        assert_eq!(
            removed,
            vec!["cursor-exten".to_string(), (crate::legacy_compat::PEER_NAME).to_string()]
        );
        assert!(config["mcpServers"].get("cursor-exten").is_none());
        assert!(config["mcpServers"].get((crate::legacy_compat::PEER_NAME)).is_none());
        assert_eq!(config["mcpServers"]["mysql-hellome"]["command"], "node");
        assert_eq!(config["mcpServers"]["linger"]["command"], "node");
        assert_eq!(config["other"], true);
    }

    #[test]
    fn disable_peer_rules_renames_linger_only() {
        let dir = std::env::temp_dir().join(format!(
            "linger-peer-rules-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let rules = dir.join(".cursor").join("rules");
        fs::create_dir_all(&rules).unwrap();
        fs::write(rules.join((crate::legacy_compat::PEER_RULE_NAME)), "linger wait").unwrap();
        fs::write(rules.join("BajieAsk.mdc"), "wait_message").unwrap();
        fs::write(rules.join("linger.mdc"), "wait_for_user_input").unwrap();

        let disabled = disable_peer_rules(&dir).unwrap();
        assert_eq!(disabled, vec![(crate::legacy_compat::PEER_RULE_NAME).to_string()]);
        assert!(!rules.join((crate::legacy_compat::PEER_RULE_NAME)).exists());
        assert!(rules.join((concat!("p", "chat.mdc.off"))).exists());
        assert!(rules.join("BajieAsk.mdc").exists());
        assert!(rules.join("linger.mdc").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
