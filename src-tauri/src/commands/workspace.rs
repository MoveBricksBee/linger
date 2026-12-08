use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::wait::WaitState;

const LINGER_RULE_FILE: &str = "linger.mdc";
const MAX_DIR_ENTRIES: usize = 1000;
const SKILL_FILE: &str = "SKILL.md";

/// `app_state_json` 热路径的 (workspace, rulesStatus) 记忆化缓存。
///
/// 该函数在每次用户操作后的 `get_state`、每一帧 bridge 事件触发的 `linger:state`
/// 广播、以及自动对话每个 driver tick 都会跑一遍；而未缓存时每跑一次都要读取并
/// JSON 解析 Cursor 的 `storage.json`，外加若干 `is_dir`/`is_file` 系统调用与规则
/// 文件读取。用 bridge_cwd 作为键做短 TTL 记忆化，使得高频调用复用同一结果，
/// 把这些同步磁盘 I/O 从交互热路径上移除。
struct WorkspaceStateCache {
    computed_at: Instant,
    bridge_cwd: Option<String>,
    workspace: Option<String>,
    rules_status: Value,
}

static WORKSPACE_STATE_CACHE: Mutex<Option<WorkspaceStateCache>> = Mutex::new(None);
static RULE_DEPLOY_ERRORS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
const WORKSPACE_STATE_TTL: Duration = Duration::from_millis(1500);

/// 取缓存的 (workspace, rulesStatus)；命中则零磁盘 I/O 返回，未命中则重算并回填。
pub(crate) fn workspace_and_rules_for_state(bridge_cwd: Option<&str>) -> (Option<String>, Value) {
    let key = bridge_cwd.map(str::to_string);
    if let Ok(guard) = WORKSPACE_STATE_CACHE.lock() {
        if let Some(cache) = guard.as_ref() {
            if cache.bridge_cwd == key && cache.computed_at.elapsed() < WORKSPACE_STATE_TTL {
                return (cache.workspace.clone(), cache.rules_status.clone());
            }
        }
    }
    let workspace = workspace_for_state(bridge_cwd);
    let rules_status = rules_status_for_workspace(workspace.as_deref());
    if let Ok(mut guard) = WORKSPACE_STATE_CACHE.lock() {
        *guard = Some(WorkspaceStateCache {
            computed_at: Instant::now(),
            bridge_cwd: key,
            workspace: workspace.clone(),
            rules_status: rules_status.clone(),
        });
    }
    (workspace, rules_status)
}

/// 丢弃记忆化结果（例如 write_rules 落盘规则后，让下一次状态立即反映安装状态）。
pub(crate) fn invalidate_workspace_state_cache() {
    if let Ok(mut guard) = WORKSPACE_STATE_CACHE.lock() {
        *guard = None;
    }
}

const LINGER_RULES: &str = r#"---
description: Linger MCP integration - keep desktop conversations persistent.
globs: *
alwaysApply: true
---

# Linger MCP Usage Directive

This workspace uses the `linger` MCP server as its wait host. Cursor may list
the server under the identifier `user-linger` (it is loaded from the user-level
`~/.cursor/mcp.json`); the tool is always named `wait_for_user_input`.

## Every turn ends with `wait_for_user_input` (mandatory, unconditional)

- Never end a turn with plain text. When your reply is ready — a result, a
  progress update, a question, a clarification, or a refusal — put the
  complete visible reply in the `message` argument of `wait_for_user_input`
  and call it as the last tool call of the turn. You may also show the reply
  in the editor, but the `message` argument must contain the whole reply.
- The call blocks until the user answers; the returned text is the user's next
  message. Continue the conversation from it and end that turn the same way.
- This applies to every conversation in this workspace, no matter how it was
  started or whether the user asked for it. There is no "Linger-managed"
  distinction and no need to check whether Linger is "available" first.
- Stop calling it only when the user explicitly ends the conversation, or when
  the tool returns an error (for example the Linger app is not running). In
  that case post the reply in the editor once and end the turn; do not retry
  in a loop.

## User decisions on every client

When the installed wait tool schema exposes `decision`, put questions that need
an explicit user choice in that field, alongside the complete `message`.
Use schemaVersion 1, a stable decisionId, revision >= 1 and questions with stable
id/prompt/options. selectionMode is single or multiple; optional questions use
required:false and private inputs use secret:true. Read decisionResponse from
the result. Never infer approval from a renewal, a timeout or ordinary chat.
Renew with identical arguments. Increment revision when the question changes.
If this host still exposes an old schema, show the choices in message and wait
for the explicit reply; reconnect its Linger MCP server to load the new schema.

## Session binding

Every chat of one Cursor window shares a single `linger` MCP process, so the
server cannot tell two conversations apart on its own.

With the Linger Cursor patch installed, Cursor supplies the composer identity on
every call and binding is automatic: that identity wins over any `sessionId` you
pass, and no `[linger]` line is emitted. Nothing to echo back.

Without the patch, your first call is auto-bound to a free Linger tab and the
reply carries a line like
`[linger] This wait was auto-bound to Linger tab sessionId "mcp-1234-1"`. Only
then, pass that exact value back as the `sessionId` argument on every later call
of this conversation — otherwise a parallel chat may take the tab over and the
two conversations get mixed up.

Either way, pass a short `title` on the first call so the tab is recognisable in
the sidebar.

## Keep-alive renewals (not a reply, not an error)

Cursor caps a single MCP tool call at 60 minutes. Shortly before that cap Linger
completes the call itself with a result whose text starts with
`__TIMEOUT_RENEW__`. Nothing happened on the user's side: the wait is still open
in the same Linger bubble. Call `wait_for_user_input` again immediately with
exactly the same arguments — same `message`, same `sessionId` / `title` /
`followups` — and the wait continues in place; the user sees nothing new. Do
not post anything else, do not shorten or rephrase the message, and do not
treat the renewal as a timeout or a failure. This can repeat every hour for as
long as the user is away.

## Follow-up chips

Pass `followups` on every `wait_for_user_input` call. For each NEW answer,
derive 2–4 short, specific next-action commands from that answer and the user's
current goal. The user must be able to send each command directly. No questions,
explanations, or generic placeholders such as 继续 / 换个做法 / 先这样. Do not
reuse the previous answer's suggestions. Pass `[]` when there is no useful next
step. A `__TIMEOUT_RENEW__` retry must replay the same `followups` alongside
`message` / `title`.

## Exclusive wait host

Call **only** `wait_for_user_input` from the `linger` MCP server. Do not call
`wait_for_user_input` from legacy wait servers, `wait_for_user_input_exten` from
`cursor-exten` / `user-cursor-exten`, `wait_message` / `reply_message` from
`tc-mcp`, or any other persistent wait-loop MCP. Those servers provide the same
function; Linger is the only wait host for this workspace.

This file is managed by Linger at `.cursor/rules/linger.mdc` and is intentionally
separate from other wait-host rule files.
"#;

/// Grok CLI 只把 `*.md` 规则放进提示词，不读 `.cursor/rules/linger.mdc`。
/// 这份正文写到 `~/.grok/rules/linger.md`，Cursor 不扫那个目录。
const GROK_LINGER_RULES: &str = r#"---
description: Linger wait host for Grok CLI sessions.
alwaysApply: true
---

# Linger MCP Usage Directive (Grok)

Grok loads this file from `~/.grok/rules/linger.md` for every project. It does
not apply to Cursor. The wait tool is `wait_for_user_input` on the `linger` MCP
server. In this client the callable name is `linger__wait_for_user_input`.

## Every turn ends with that tool (mandatory)

- Never end a turn with plain text only. When the reply is ready — a result, a
  progress update, a question, a clarification, or a refusal — put the complete
  visible reply in the `message` argument and call the tool as the last tool
  call of the turn. You may also show the reply in the terminal, but `message`
  must contain the whole reply.
- The call blocks until the user answers in Linger. The returned text is the
  next message. Continue from it and end that turn the same way.
- This applies to every interactive Grok conversation, whether or not the user
  mentioned Linger.
- Stop calling it only when the user explicitly ends the conversation, or when
  the tool returns an error (Linger is not running). Then post the reply once
  in the terminal and stop. Do not retry in a loop.

## Who calls

Call it from the primary interactive session only. Do not call it when the
prompt says you are a subagent, a reviewer writing notes for a parent agent,
or when the session is non-interactive. Those turns finish normally; the
parent session ends with the tool.

## Session binding

Grok does not install the Cursor composer patch, so Linger cannot see which
chat this is. Omit `sessionId` on the first call of a conversation. The reply
includes a line like `[linger] ... sessionId "mcp-1234-1"`. Pass that exact
value back as `sessionId` on every later call. Also pass a short `title` on
the first call.

## Keep-alive

If the tool result text starts with `__TIMEOUT_RENEW__`, call the tool again
immediately with the same `message`, `sessionId`, `title`, and `followups`.
That is not a user reply and not an error.

## Replaced wait

If the tool result starts with `__WAIT_SUPERSEDED__`, that call was replaced
by a newer `wait_for_user_input` in the same turn. It is not the user. Do not
answer it. Do not call the tool again until the newer call returns.

## Follow-ups

Pass `followups` on every call. For each NEW answer, derive 2–4 short, specific
next-action commands from that answer and the user's current goal. No questions,
explanations, or generic placeholders such as 继续 / 换个做法 / 先这样. Do not
reuse the previous answer's suggestions. Pass `[]` when there is no useful next
step. A renew retry must reuse the same `followups`.

## Exclusive wait host

Call only the linger server's `wait_for_user_input`. Do not call
`wait_for_user_input` from legacy wait servers, `wait_for_user_input_exten`, `wait_message`
/ `reply_message` from `tc-mcp`, or any other persistent wait-loop MCP.
"#;

#[tauri::command(async)]
pub fn refresh_workspace(wait: State<WaitState>) -> Result<Value, String> {
    let bridge_cwd = wait.bridge_cwd();
    let (workspace, rules_status) = workspace_and_rules_for_state(bridge_cwd.as_deref());
    Ok(json!({
        "workspace": workspace,
        "recent": recent_workspaces(),
        "rulesStatus": rules_status,
    }))
}

#[tauri::command(async)]
pub fn get_recent_workspaces() -> Result<Vec<String>, String> {
    Ok(recent_workspaces())
}

/// 新建会话的项目下拉：按路径读当前分支。键是归一路径，没有分支的路径不返回。
#[tauri::command(async)]
pub fn linger_workspace_branches(paths: Vec<String>) -> Result<BTreeMap<String, String>, String> {
    Ok(crate::mobile::git_branch::branches_for(&paths))
}

#[tauri::command(async)]
pub fn get_active_workspace() -> Result<Option<String>, String> {
    Ok(active_workspace_path())
}

/// 仍未实现：返回 `null` 前端会按「没有活动文件」处理（它自己就有 `?? "null"`
/// 的日志分支），所以这里不会引起异常，只是文件树里永远不会高亮当前打开的文件。
///
/// 真要实现得读 Cursor 的 `state.vscdb`（每个工作区一个 SQLite 库，活动编辑器存在
/// `ItemTable` 的 memento 里），这需要新引入一个 SQLite 依赖——留待确认后再做。
#[tauri::command(async)]
pub fn get_active_file(cwd: Option<String>) -> Result<Value, String> {
    let _ = cwd;
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn read_dir_tree(path: String) -> Result<Vec<Value>, String> {
    let dir = PathBuf::from(path);
    if !dir.is_dir() {
        return Err(format!("not a directory: {}", normalize_path(&dir)));
    }

    let mut nodes = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", normalize_path(&dir)))? {
        let entry = entry.map_err(|e| format!("read entry in {}: {e}", normalize_path(&dir)))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() {
            continue;
        }
        let metadata = entry.metadata().ok();
        let is_dir = metadata.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let modified = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let size = metadata
            .as_ref()
            .and_then(|m| if m.is_file() { Some(m.len()) } else { None });

        nodes.push(json!({
            "name": name,
            "path": normalize_path(&path),
            "is_dir": is_dir,
            "size": size,
            "modified": modified,
        }));

        if nodes.len() >= MAX_DIR_ENTRIES {
            break;
        }
    }

    nodes.sort_by(|a, b| {
        let a_dir = a.get("is_dir").and_then(Value::as_bool).unwrap_or(false);
        let b_dir = b.get("is_dir").and_then(Value::as_bool).unwrap_or(false);
        b_dir.cmp(&a_dir).then_with(|| {
            a.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
                .cmp(
                    &b.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase(),
                )
        })
    });

    Ok(nodes)
}

#[tauri::command(async)]
pub fn write_rules(app: AppHandle, wait: State<WaitState>) -> Result<Option<String>, String> {
    let bridge_cwd = wait.bridge_cwd();
    let Some(workspace) = workspace_for_state(bridge_cwd.as_deref()) else {
        return Ok(None);
    };

    let rules_path = write_rules_for_workspace(&workspace)?;

    // 规则刚落盘：丢弃记忆化的 rulesStatus，让紧随其后的状态广播反映最新安装状态。
    invalidate_workspace_state_cache();

    // write_rules 的前端调用只等待文件路径，不会主动重新 fetchState。
    // 立即推送状态增量，避免规则已落盘但标题栏仍显示“未配置”。
    let store = app.state::<crate::store::Store>();
    let live = app
        .try_state::<crate::autochat::LingerBridge>()
        .map(|bridge| bridge.composer_live());
    if let Err(error) = super::desktop_state::emit_state(&app, &store, wait.inner(), live.as_ref())
    {
        eprintln!("[workspace] emit state after write_rules failed: {error}");
    }

    Ok(Some(normalize_path(&rules_path)))
}

#[tauri::command(async)]
pub fn resolve_exclusive_wait(
    app: AppHandle,
    wait: State<WaitState>,
    payload: super::Payload,
) -> Result<Value, String> {
    super::log_call("resolve_exclusive_wait", &payload);
    let confirmed = payload
        .as_ref()
        .and_then(|v| v.get("confirm"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !confirmed {
        return Err("resolve_exclusive_wait requires confirm:true".into());
    }

    let bridge_cwd = wait.bridge_cwd();
    let Some(workspace) = workspace_for_state(bridge_cwd.as_deref()) else {
        return Err("no workspace".into());
    };
    let mcp_json = super::mcp_peers::default_mcp_json_path();
    let mut result = resolve_exclusive_wait_at(&workspace, &mcp_json)?;
    match super::mcp_install::ensure_linger_entry() {
        Ok(_) => result["lingerReady"] = json!(true),
        Err(error) => {
            result["lingerReady"] = json!(false);
            result["lingerError"] = json!(error);
        }
    }

    invalidate_workspace_state_cache();
    let store = app.state::<crate::store::Store>();
    let live = app
        .try_state::<crate::autochat::LingerBridge>()
        .map(|bridge| bridge.composer_live());
    if let Err(error) = super::desktop_state::emit_state(&app, &store, wait.inner(), live.as_ref())
    {
        eprintln!("[workspace] emit state after resolve_exclusive_wait failed: {error}");
    }
    Ok(result)
}

fn resolve_exclusive_wait_at(workspace: &str, mcp_json: &Path) -> Result<Value, String> {
    let rules_path = write_rules_for_workspace(workspace)?;
    let disabled_rules = super::mcp_peers::disable_peer_rules(Path::new(workspace))?;
    let removed_mcp_keys = super::mcp_peers::remove_peer_servers_file(mcp_json)?;
    Ok(json!({
        "ok": true,
        "disabledRules": disabled_rules,
        "removedMcpKeys": removed_mcp_keys,
        "rulesPath": normalize_path(&rules_path),
        "lingerReady": true,
        "leftoverNote": super::mcp_peers::leftover_note(&removed_mcp_keys),
    }))
}

pub(crate) fn ensure_active_workspace_rules() {
    // 跟有没有打开 Cursor 工作区无关：Grok 项目靠用户级规则命中，不能被提前 return 掉。
    if let Err(error) = ensure_grok_user_rule() {
        eprintln!("[workspace] grok user rule failed: {error}");
    }
    if let Err(error) = ensure_claude_user_rule() {
        eprintln!("[workspace] claude user rule failed: {error}");
    }
    if let Err(error) = ensure_antigravity_user_rule() {
        eprintln!("[workspace] antigravity user rule failed: {error}");
    }
    if let Err(error) = super::mcp_install::ensure_external_client_mcp() {
        eprintln!("[workspace] external mcp failed: {error}");
    }
    if let Err(error) = super::mcp_install::ensure_kiro_agents() {
        eprintln!("[workspace] kiro agents failed: {error}");
    }
    if let Err(error) = ensure_codex_wait_block() {
        eprintln!("[workspace] codex wait block failed: {error}");
    }
    let Some(workspace) = active_workspace_path() else {
        eprintln!("[workspace] no active workspace; skip automatic rule deployment");
        return;
    };
    match write_rules_for_workspace(&workspace) {
        Ok(path) => eprintln!("[workspace] rules ready: {}", normalize_path(&path)),
        Err(error) => eprintln!("[workspace] automatic rule deployment failed: {error}"),
    }
}

/// 写 `%USERPROFILE%/.grok/rules/linger.md`。已是同一正文则不改文件时间。
pub(crate) fn ensure_grok_user_rule() -> Result<bool, String> {
    let Some(path) = grok_user_rule_path() else {
        return Err("USERPROFILE/HOME not set; cannot write Grok linger rule".into());
    };
    ensure_grok_rule_contents(&path)
}

pub(crate) fn ensure_claude_user_rule() -> Result<bool, String> {
    let Some(path) = claude_user_rule_path() else {
        return Err("USERPROFILE/HOME not set; cannot write Claude linger rule".into());
    };
    write_rule_if_changed(&path, &claude_linger_rules())
}

fn claude_user_rule_path() -> Option<PathBuf> {
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".claude")
            .join("rules")
            .join("linger.md"),
    )
}

pub(crate) fn ensure_antigravity_user_rule() -> Result<bool, String> {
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
        let plugin_dir = PathBuf::from(&home)
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("linger");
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
        let bridge = PathBuf::from(&home)
            .join("AppData")
            .join("Roaming")
            .join("com.linger.app")
            .join("linger_mcp_bridge.js");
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
        if write_rule_if_changed(
            &mcp_cfg_path,
            &serde_json::to_string_pretty(&mcp_cfg).unwrap_or_default(),
        )? {
            changed = true;
        }
    }
    Ok(changed)
}

fn antigravity_mcp_instructions_path() -> Option<PathBuf> {
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join("antigravity")
            .join("mcp")
            .join("linger")
            .join("instructions.md"),
    )
}

fn antigravity_user_rule_path() -> Option<PathBuf> {
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join("rules")
            .join("linger.md"),
    )
}

pub(crate) fn antigravity_linger_rules() -> String {
    let mut body = GROK_LINGER_RULES
        .replace(
            "Grok loads this file from `~/.grok/rules/linger.md` for every project. It does\nnot apply to Cursor.",
            "Antigravity loads this file for Linger sessions. It does not apply to Cursor.",
        )
        .replace(
            "In this client the callable name is `linger__wait_for_user_input`.",
            "In Antigravity, call `wait_for_user_input` directly, or via `call_mcp_tool` with `ServerName: \"linger\"`, `ToolName: \"wait_for_user_input\"`.",
        )
        .replace("Grok CLI", "Antigravity")
        .replace("Grok", "Antigravity")
        .replace("~/.grok/rules/linger.md", "~/.gemini/antigravity/mcp/linger/instructions.md")
        .replace(
            "If the tool result text starts with `__TIMEOUT_RENEW__`, call the tool again\nimmediately with the same `message`, `sessionId`, `title`, and `followups`.\nThat is not a user reply and not an error.",
            "If the tool result starts with `__TIMEOUT_RENEW__`, call the tool again\nimmediately. When the result provides an Arguments object with `renewalId`,\ncopy that object as-is. For older bridges, reuse the original arguments.\nThe wait continues until a user reply arrives.",
        )
        .replace(
            "A renew retry must reuse the same `followups`.",
            "The bridge keeps the previous followups on a `renewalId` retry.",
        );
    body.push_str(
        "\n## User interrupt\n\nIf the user interrupts the turn, do not call `wait_for_user_input` again until the user sends another message. A stopped turn stays stopped.\n",
    );
    body
}

fn claude_linger_rules() -> String {
    let mut body = GROK_LINGER_RULES
        .replace("Grok CLI", "Claude Code")
        .replace("Grok", "Claude")
        .replace("~/.grok/rules/linger.md", "~/.claude/rules/linger.md");
    body.push_str(
        "\n## User interrupt\n\nIf the user interrupts the turn, do not call `wait_for_user_input` again until the user sends another message. A stopped turn stays stopped.\n",
    );
    body
}

/// kiro-cli 的等待指令。写进 Linger 自己的 agent（`~/.kiro/agents/linger*.json` 的 `prompt`），
/// 不写全局 steering，Kiro IDE 不会加载它。
pub(crate) fn kiro_linger_rules() -> String {
    let mut body = GROK_LINGER_RULES
        .replace(
            "Grok loads this file from `~/.grok/rules/linger.md` for every project.",
            "kiro-cli loads this as the prompt of the Linger agent (`--agent linger` or `linger-acp`). Kiro IDE does not load it.",
        )
        .replace(
            "In this client the callable name is `linger__wait_for_user_input`.",
            "In this client the tool may be listed with the server prefix, for example `@linger/wait_for_user_input`.",
        )
        .replace("Grok CLI", "Kiro CLI")
        .replace("Grok", "Kiro");
    if let Some(end) = body
        .strip_prefix("---\n")
        .and_then(|rest| rest.find("\n---\n"))
    {
        body = body[end + "---\n".len() + "\n---\n".len()..]
            .trim_start()
            .to_string();
    }
    body.push_str(
        "\n## User interrupt\n\nIf the user interrupts the turn, do not call `wait_for_user_input` again until the user sends another message. A stopped turn stays stopped.\n",
    );
    body
}

pub(crate) fn ensure_codex_wait_block() -> Result<bool, String> {
    let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) else {
        return Err("USERPROFILE/HOME not set; cannot write Codex wait block".into());
    };
    let path = PathBuf::from(home).join(".codex").join("AGENTS.md");
    ensure_codex_wait_block_at(&path)
}

const CODEX_WAIT_BLOCK: &str = r#"<!-- linger-wait -->
# Linger

Use `wait_for_user_input` on the linger MCP server for every interactive reply.
Put the complete visible answer in its `message` argument and call the tool.
The returned text is the user's NEXT message, even though it arrives as a tool
result. Answer it and call the tool again with the SAME `sessionId` and your
NEW answer in `message`. A plain final response is not delivered to Linger and
does not arm the next wait. Keep this conversation loop running.

For each new substantive answer, including completed work, write 2–4 short
`followups` commands drawn from the current answer and the user's goal. Consider
how the user could verify, review, or use the result after the task is complete.
Put these reply-specific commands in `followups`. Use `[]` only when there is no
useful action, the user opts out, or the reply only reports progress or asks for
a decision. Replay the same `followups` on keep-alive renewals.

When a result starts with `__TIMEOUT_RENEW__`, immediately repeat the call with
exactly the same arguments. It is a keep-alive, not the user and not an error.
`__WAIT_SUPERSEDED__` is not the user; do not answer or reopen that replaced wait.
Stop on a tool error or explicit user stop/interrupt. After an interruption,
do not call the wait again until the user sends another message.
<!-- /linger-wait -->
"#;

pub(crate) fn ensure_codex_wait_block_at(path: &Path) -> Result<bool, String> {
    let marker = "<!-- linger-wait -->";
    let end_marker = "<!-- /linger-wait -->";
    let legacy = format!(
        "{marker}\n# Linger\n\nCall `wait_for_user_input` on the linger MCP server at the end of every interactive turn. `__WAIT_SUPERSEDED__` is not the user. After the user interrupts, do not call the wait again until the user sends another message.\n"
    );
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let normalized = existing.replace("\r\n", "\n");
    let next = if normalized.contains(CODEX_WAIT_BLOCK) {
        return Ok(false);
    } else if normalized.contains(&legacy) {
        normalized.replacen(&legacy, CODEX_WAIT_BLOCK, 1)
    } else if let Some(start) = normalized.find(marker) {
        let Some(end) = normalized[start..].find(end_marker) else {
            // An unrecognised user-authored block is not ours to replace.
            return Ok(false);
        };
        let end = start + end + end_marker.len();
        format!(
            "{}{}{}",
            &normalized[..start],
            CODEX_WAIT_BLOCK.trim_end(),
            &normalized[end..]
        )
    } else {
        format!("{}\n{}", normalized.trim_end(), CODEX_WAIT_BLOCK)
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(&path, next).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(true)
}

pub(crate) fn grok_user_rule_path() -> Option<PathBuf> {
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".grok")
            .join("rules")
            .join("linger.md"),
    )
}

fn ensure_grok_rule_contents(path: &Path) -> Result<bool, String> {
    write_rule_if_changed(path, GROK_LINGER_RULES)
}

pub(crate) fn write_rules_for_workspace(workspace: &str) -> Result<PathBuf, String> {
    let result = write_workspace_rules(workspace);
    record_rule_deployment(workspace, result.as_ref().err());
    if result.is_ok() {
        invalidate_workspace_state_cache();
    }
    result
}

fn record_rule_deployment(workspace: &str, error: Option<&String>) {
    let key = normalize_path(Path::new(workspace));
    let changed = if let Ok(mut errors) = RULE_DEPLOY_ERRORS.lock() {
        if let Some(error) = error {
            errors.insert(key, error.clone()).as_ref() != Some(error)
        } else {
            errors.remove(&key).is_some()
        }
    } else {
        false
    };
    if changed {
        invalidate_workspace_state_cache();
    }
}

fn write_workspace_rules(workspace: &str) -> Result<PathBuf, String> {
    let rules_path = PathBuf::from(workspace)
        .join(".cursor")
        .join("rules")
        .join(LINGER_RULE_FILE);
    ensure_rule_contents(&rules_path)?;
    let anti_rules = antigravity_linger_rules();
    let gemini_path = PathBuf::from(workspace).join("GEMINI.md");
    let _ = write_workspace_rule_block(&gemini_path, &anti_rules);
    let agents_path = PathBuf::from(workspace).join("AGENTS.md");
    let _ = write_workspace_rule_block(&agents_path, &anti_rules);
    let anti_path = PathBuf::from(workspace)
        .join(".agents")
        .join("rules")
        .join("linger.md");
    let _ = write_rule_if_changed(&anti_path, &anti_rules);
    Ok(rules_path)
}

/// 共享项目指令只能更新 Linger 区块，不能覆盖用户的其它约定。
fn write_workspace_rule_block(path: &Path, body: &str) -> Result<bool, String> {
    const START: &str = "<!-- linger-workspace-rules -->";
    const END: &str = "<!-- /linger-workspace-rules -->";
    let existing = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    let block = format!("{START}\n{}\n{END}\n", body.trim_end());
    let next = if let Some(start) = existing.find(START) {
        let end = existing[start..]
            .find(END)
            .ok_or_else(|| format!("unclosed Linger rule block: {}", path.display()))?;
        let end = start + end + END.len();
        format!(
            "{}{}{}",
            &existing[..start],
            block.trim_end(),
            &existing[end..]
        )
    } else if existing.is_empty() || existing == body {
        block
    } else {
        format!("{}\n\n{}", existing.trim_end(), block)
    };
    write_rule_if_changed(path, &next)
}

fn ensure_rule_contents(path: &Path) -> Result<bool, String> {
    write_rule_if_changed(path, LINGER_RULES)
}

fn write_rule_if_changed(path: &Path, body: &str) -> Result<bool, String> {
    if fs::read_to_string(path).ok().as_deref() == Some(body) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", normalize_path(parent)))?;
    }
    fs::write(path, body).map_err(|e| format!("write {}: {e}", normalize_path(path)))?;
    Ok(true)
}

/// 心跳 / 预建自动写入用的安全门：必须是真实目录，且不是用户主目录或系统路径。
pub(crate) fn is_safe_auto_rule_target(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let path = Path::new(trimmed);
    if !path.is_dir() {
        return false;
    }
    let normalized = normalize_path(path);
    let lower = normalized.to_ascii_lowercase();
    if is_blocked_system_workspace(&lower) {
        return false;
    }
    for key in ["USERPROFILE", "HOME"] {
        if let Ok(home) = env::var(key) {
            if same_workspace(&normalized, &normalize_path(Path::new(&home))) {
                return false;
            }
        }
    }
    true
}

/// 挡系统目录和 Cursor 自己的用户目录，不挡 `AppData/Local/Temp`（单测与临时工程）。
fn is_blocked_system_workspace(lower: &str) -> bool {
    if lower.contains("/windows/") || lower.ends_with("/windows") {
        return true;
    }
    if lower.contains("/program files") {
        return true;
    }
    if lower.ends_with("/appdata")
        || lower.ends_with("/appdata/roaming")
        || lower.ends_with("/appdata/local")
        || lower.ends_with("/appdata/locallow")
    {
        return true;
    }
    if lower.contains("/appdata/roaming/cursor") || lower.contains("/appdata/local/programs") {
        return true;
    }
    if lower == "/applications"
        || lower.starts_with("/applications/")
        || lower == "/system"
        || lower.starts_with("/system/")
        || lower == "/library"
        || lower.starts_with("/library/")
        || lower == "/usr"
        || lower.starts_with("/usr/")
        || lower == "/opt"
        || lower.starts_with("/opt/")
        || lower.contains("/library/application support/cursor")
    {
        return true;
    }
    false
}

/// 缺失和过期规则都自动更新；当前模板不重复写。不安全目标跳过。
pub(crate) fn ensure_workspace_rule(workspace: &str) -> Result<bool, String> {
    if !is_safe_auto_rule_target(workspace) {
        return Ok(false);
    }
    let rules_path = PathBuf::from(workspace)
        .join(".cursor")
        .join("rules")
        .join(LINGER_RULE_FILE);
    // 心跳只维护 Cursor 的专属规则，不重写共享的 AGENTS.md / GEMINI.md。
    let result = if rule_is_installed(workspace) {
        ensure_rule_contents(&rules_path)
    } else {
        write_rules_for_workspace(workspace).map(|_| true)
    };
    record_rule_deployment(workspace, result.as_ref().err());
    if matches!(&result, Ok(true)) {
        invalidate_workspace_state_cache();
    }
    result
}

/// 对一组打开的工作区根补写规则。去重；单条失败只打日志。返回刚写过的数量。
pub(crate) fn ensure_rules_for_open_workspaces<I, S>(paths: I) -> usize
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = BTreeSet::new();
    let mut wrote = 0usize;
    for path in paths {
        let raw = path.as_ref().trim();
        if raw.is_empty() {
            continue;
        }
        let key = crate::host::dedupe_workspace_key(
            &normalize_path(Path::new(raw)),
            cfg!(target_os = "macos"),
        );
        if !seen.insert(key) {
            continue;
        }
        match ensure_workspace_rule(raw) {
            Ok(true) => {
                wrote += 1;
                eprintln!(
                    "[workspace] auto-wrote rule: {}",
                    normalize_path(Path::new(raw))
                );
            }
            Ok(false) => {}
            Err(error) => {
                eprintln!("[workspace] auto-write rule failed for {raw}: {error}");
            }
        }
    }
    wrote
}

pub(crate) fn active_workspace_path() -> Option<String> {
    recent_workspaces().into_iter().next()
}

pub(crate) fn workspace_for_state(bridge_cwd: Option<&str>) -> Option<String> {
    let recent = recent_workspaces();
    let bridge = bridge_cwd
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .map(|path| normalize_path(&path));

    // Cursor 从用户级 mcp.json 启动 stdio 进程时，process.cwd() 往往是用户目录，
    // 并不代表当前编辑器工作区。只有该目录已经安装规则，或也出现在 Cursor 的
    // 最近工作区列表里时才信任它；否则优先使用真正包含 Linger 规则的工作区。
    if let Some(path) = bridge.as_deref().filter(|path| rule_is_installed(path)) {
        return Some(path.to_string());
    }
    if let Some(path) = recent.iter().find(|path| rule_is_installed(path)) {
        return Some(path.clone());
    }
    if let Some(path) = bridge.filter(|path| {
        recent
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(path))
    }) {
        return Some(path);
    }
    recent.into_iter().next()
}

/// 扫 `.cursor/skills`，供 composer 里 `/` 唤起的技能菜单使用。
///
/// 前端按 `{ name, description }` 逐项渲染（`SkillSuggestMenu`：`/名字` 加一行灰字描述），
/// 所以必须回数组。用户级先扫、工作区级后扫：同名时工作区的定义盖掉全局的。
#[tauri::command(async)]
pub fn list_cursor_skills(cwd: Option<String>) -> Result<Value, String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        roots.push(PathBuf::from(home).join(".cursor").join("skills"));
    }
    if let Some(cwd) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        roots.push(PathBuf::from(cwd).join(".cursor").join("skills"));
    }

    let mut skills: BTreeMap<String, String> = BTreeMap::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(body) = fs::read_to_string(dir.join(SKILL_FILE)) else {
                continue; // 没有 SKILL.md 的目录不是技能
            };
            skills.insert(name, skill_description(&body));
        }
    }

    Ok(Value::Array(
        skills
            .into_iter()
            .map(|(name, description)| json!({ "name": name, "description": description }))
            .collect(),
    ))
}

/// 取 SKILL.md frontmatter 里的 `description`。
///
/// 单行和 YAML 折叠块（`>-` / `|` 后跟缩进行）都要认：技能作者两种写法都在用，只认单行
/// 的话折叠块会在菜单里显示成一个孤零零的 `>-`。
pub(crate) fn skill_description(body: &str) -> String {
    let mut lines = body.lines();
    if lines.next().map(str::trim) != Some("---") {
        return String::new();
    }
    let mut folded: Vec<String> = Vec::new();
    let mut collecting = false;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if collecting {
            if line.starts_with(' ') || line.starts_with('\t') {
                folded.push(line.trim().to_string());
                continue;
            }
            break;
        }
        let Some(rest) = line.strip_prefix("description:") else {
            continue;
        };
        let value = rest.trim();
        if matches!(value, ">" | ">-" | "|" | "|-") {
            collecting = true;
            continue;
        }
        return value.trim_matches(['"', '\'']).to_string();
    }
    folded.join(" ")
}

/// 这个目录是不是 Linger 托管的工作区（规则文件在不在）。只看文件存在，不比内容：
/// 对话流预建拿它当门禁，规则过时的项目也仍然是「在用 Linger 的项目」。
pub(crate) fn rule_is_installed(workspace: &str) -> bool {
    PathBuf::from(workspace)
        .join(".cursor")
        .join("rules")
        .join(LINGER_RULE_FILE)
        .is_file()
}

pub(crate) fn rules_status_for_workspace(workspace: Option<&str>) -> Value {
    rules_status_at(
        workspace,
        Some(super::mcp_peers::default_mcp_json_path().as_path()),
    )
}

pub(crate) fn rules_status_at(workspace: Option<&str>, mcp_json: Option<&Path>) -> Value {
    let Some(workspace) = workspace else {
        return Value::Null;
    };

    let workspace_path = PathBuf::from(workspace);
    let rules_path = workspace_path
        .join(".cursor")
        .join("rules")
        .join(LINGER_RULE_FILE);
    let disabled_path = rules_path.with_extension("mdc.off");
    let normalized_rules = normalize_path(&rules_path);
    let normalized_workspace = normalize_path(&workspace_path);

    // 状态检查与自动更新都比较当前模板，避免旧文件存在却永远跳过自动更新。
    let (mut status, mut message) = if rules_path.is_file() {
        match fs::read_to_string(&rules_path) {
            Ok(content) if content == LINGER_RULES => ("ok", "Linger workspace rule is installed."),
            Ok(_) => (
                "missing",
                "Linger workspace rule is outdated; write it again to refresh.",
            ),
            Err(e) => ("error", return_error_message(e)),
        }
    } else if disabled_path.is_file() {
        (
            "missing",
            "Linger workspace rule is disabled or not currently installed.",
        )
    } else {
        ("missing", "Linger workspace rule is not installed.")
    };

    let peers = super::mcp_peers::collect_peers(Some(&workspace_path), mcp_json);
    let peer_json: Vec<Value> = peers
        .iter()
        .map(super::mcp_peers::PeerRef::to_json)
        .collect();
    if status == "ok" && !peers.is_empty() {
        status = "conflict";
        message = "检测到同功能 wait MCP / 规则，Linger 无法独占。";
    }

    let deployment_error = RULE_DEPLOY_ERRORS
        .lock()
        .ok()
        .and_then(|errors| errors.get(&normalized_workspace).cloned());
    if deployment_error.is_some() && matches!(status, "missing" | "error") {
        status = "error";
    }

    json!({
        "status": status,
        "path": normalized_rules,
        "workspace": normalized_workspace,
        "timestamp": crate::store::now_ms(),
        "message": message,
        "deploymentError": deployment_error,
        "peers": peer_json,
    })
}

fn return_error_message(error: std::io::Error) -> &'static str {
    eprintln!("[workspace] read Linger rule failed: {error}");
    "Linger workspace rule exists but cannot be read."
}

fn recent_workspaces() -> Vec<String> {
    let mut candidates = Vec::new();

    if let Some(storage) = cursor_storage_json().and_then(|path| fs::read_to_string(path).ok()) {
        match serde_json::from_str::<Value>(&storage) {
            Ok(value) => collect_workspace_candidates(&value, &mut candidates),
            Err(e) => {
                eprintln!("[workspace] Cursor storage JSON parse failed, scanning URIs: {e}");
                collect_workspace_candidates_from_raw(&storage, &mut candidates);
            }
        }
    }

    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd);
    }

    existing_unique_dirs(candidates)
}

fn cursor_storage_json() -> Option<PathBuf> {
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    let home = env::var_os("HOME").map(PathBuf::from);
    crate::host::cursor_storage_json_path(
        appdata.as_deref(),
        home.as_deref(),
        cfg!(target_os = "macos"),
    )
}

fn collect_workspace_candidates(value: &Value, out: &mut Vec<PathBuf>) {
    push_uri(
        value
            .pointer("/windowsState/lastActiveWindow/folder")
            .and_then(Value::as_str),
        out,
    );
    push_uri(
        value
            .pointer("/windowsState/lastActiveWindow/workspace")
            .and_then(Value::as_str),
        out,
    );

    if let Some(folders) = value
        .pointer("/backupWorkspaces/folders")
        .and_then(Value::as_array)
    {
        for folder in folders {
            push_uri(folder.get("folderUri").and_then(Value::as_str), out);
        }
    }

    if let Some(workspaces) = value
        .pointer("/profileAssociations/workspaces")
        .and_then(Value::as_object)
    {
        for uri in workspaces.keys() {
            push_uri(Some(uri), out);
        }
    }
}

fn collect_workspace_candidates_from_raw(raw: &str, out: &mut Vec<PathBuf>) {
    if let Some(last_active) = raw.find("\"lastActiveWindow\"") {
        if let Some(uri) = find_file_uri(&raw[last_active..]) {
            push_uri(Some(&uri), out);
        }
    }

    let mut offset = 0;
    while let Some(relative) = raw[offset..].find("file://") {
        let start = offset + relative;
        let tail = &raw[start..];
        let end = tail
            .find(|ch: char| ch == '"' || ch == '\'' || ch.is_whitespace())
            .unwrap_or(tail.len());
        push_uri(Some(&tail[..end]), out);
        offset = start + end;
    }
}

fn find_file_uri(raw: &str) -> Option<String> {
    let start = raw.find("file://")?;
    let tail = &raw[start..];
    let end = tail
        .find(|ch: char| ch == '"' || ch == '\'' || ch.is_whitespace())
        .unwrap_or(tail.len());
    Some(tail[..end].to_string())
}

fn push_uri(uri: Option<&str>, out: &mut Vec<PathBuf>) {
    if let Some(path) = uri.and_then(file_uri_to_path) {
        out.push(path);
    }
}

fn existing_unique_dirs(paths: Vec<PathBuf>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();

    for path in paths {
        if !path.is_dir() {
            continue;
        }

        let normalized = normalize_path(&path);
        let key = normalized.to_lowercase();
        if seen.insert(key) {
            result.push(normalized);
        }
    }

    result
}

pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = percent_decode(rest)?;
    let mut path = decoded.as_str();

    if path.starts_with('/') && path.len() >= 4 && path.as_bytes().get(2) == Some(&b':') {
        path = &path[1..];
    }

    Some(PathBuf::from(path.replace('/', "\\")))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = *bytes.get(i + 1)?;
            let lo = *bytes.get(i + 2)?;
            out.push(hex(hi)? * 16 + hex(lo)?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).ok()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn normalize_path(path: &Path) -> String {
    normalize_path_str(&path.to_string_lossy())
}

/// 只认得出是「Cursor 真的打开过的工作区」的路径，才拿去给会话盖章。
///
/// 桥接器在 `WORKSPACE_FOLDER_PATHS` 缺失时会回落到 `process.cwd()`，而 MCP 是**用户级**
/// stdio 进程，那个 cwd 是 Cursor 自己的目录，跟编辑器里打开的项目毫无关系。盖上这种
/// 假路径比留空更糟：它会把几个项目的会话并进同一组，还会让跨项目断言拿着假判据去拒
/// 真投递。宁可留 `None`——「未归类」是看得见的降级，张冠李戴不是。
///
/// 判据两条，命中一条即可：目录下有 `.cursor/`（工作区级规则与 MCP 配置都放这儿），
/// 或它出现在 Cursor 自己记的最近工作区里。
///
/// **不做 `canonicalize`**：它在 Windows 会产出 `\\?\` 前缀——正是 `normalize_path` 要剥
/// 掉的那个——且结果可能与 Cursor 上报的字符串对不上，反而把一个项目劈成两组。
/// Grok CLI 每个进程只服务一个仓库，cwd 就是项目目录。
/// Cursor 那条「必须有 workspaceFolders」的门不适用于它。
pub(crate) fn verify_grok_workspace_path(candidate: &str) -> Option<String> {
    if !is_safe_auto_rule_target(candidate) {
        return None;
    }
    Some(normalize_path(Path::new(candidate.trim())))
}

/// Linger 自己编出来的目录：`src-tauri`，以及它下面的 `target/release`、`target/debug`。
///
/// 只用于工作区主张。内嵌等待改绑仍看更窄的「路径恰好以 `/linger/src-tauri` 结尾」，
/// 免得把已经盖在编译产物上的真会话当成临时号删掉。
pub(crate) fn is_linger_host_output_dir(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let norm = norm.trim_end_matches('/');
    norm.ends_with("/linger/src-tauri") || norm.contains("/linger/src-tauri/")
}

/// Grok CLI 会话目录里的 cwd 才是这条对话的项目。
/// 用户主目录和 Linger 编译产物不当项目章。
pub(crate) fn claim_from_grok_cli_cwd(cwd: &str) -> WorkspaceClaim {
    if is_linger_host_output_dir(cwd) {
        return WorkspaceClaim::Unknown;
    }
    match verify_grok_workspace_path(cwd) {
        Some(path) if !is_linger_host_output_dir(&path) => WorkspaceClaim::Authoritative(path),
        _ => WorkspaceClaim::Unknown,
    }
}

/// 启动时按 `summary.json` 的 `info.cwd` 重盖 Grok 会话。
/// 进程 cwd 经常是 `linger.exe` 所在的 `target/release`，跟对话打开的仓库不是一回事。
pub fn restamp_grok_cli_workspaces(store: &crate::store::Store) -> Result<usize, String> {
    let Some(root) = crate::platforms::grok_file::sessions_root() else {
        return Ok(0);
    };
    restamp_grok_cli_workspaces_in(store, &root)
}

pub(crate) fn restamp_grok_cli_workspaces_in(
    store: &crate::store::Store,
    root: &Path,
) -> Result<usize, String> {
    let rows: Vec<(String, String)> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| session.extra.get("platform").and_then(Value::as_str) == Some("grok"))
            .filter_map(|session| {
                let grok_id = session
                    .extra
                    .get("grokSessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())?;
                Some((session.id.clone(), grok_id.to_string()))
            })
            .collect()
    });
    let mut changed = 0usize;
    for (linger_id, grok_id) in rows {
        let Some(cwd) = crate::platforms::grok_file::session_cwd_in(root, &grok_id) else {
            continue;
        };
        let wrote = match claim_from_grok_cli_cwd(&cwd) {
            WorkspaceClaim::Authoritative(path) => store.op_restamp_workspace(&linger_id, &path)?,
            WorkspaceClaim::Reported(_) | WorkspaceClaim::Unknown => {
                store.op_clear_workspace(&linger_id)?
            }
        };
        if wrote {
            changed += 1;
        }
    }
    Ok(changed)
}

pub(crate) fn verify_workspace_path(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return None;
    }
    let normalized = normalize_path(&path);
    if path.join(".cursor").is_dir() {
        return Some(normalized);
    }
    recent_workspaces()
        .iter()
        .any(|known| same_workspace(known, &normalized))
        .then_some(normalized)
}

/// 两个工作区路径算不算同一个。大小写不敏感，照抄 `existing_unique_dirs` 的去重约定。
pub(crate) fn same_workspace(a: &str, b: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        return crate::host::mac_paths_equal(a, b);
    }
    #[cfg(not(target_os = "macos"))]
    {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// 一条等待带来的工作区主张，按可信度分级。
///
/// 分级只影响两件事：能不能改写已有的章，以及对不上时该拒等待还是该改章。
///
/// - `Authoritative` —— Cursor 全局库里按**对话**记的 `composerHeaders.workspaceId`。
///   agent 与桥接都碰不到它，没有被冒名的路径，所以它说了算，也是侧栏分组的唯一依据。
/// - `Reported` —— 桥接上报的 `WORKSPACE_FOLDER_PATHS`。它是**进程级**的，而整个 Cursor
///   应用共用一个 stdio MCP 进程，分不开同进程里属于不同仓库的对话。只用来挡
///   「号被另一个项目捡走」，**不**锁分组。
/// - `Unknown` —— 两条都没有（老桥接、无文件夹窗口、库里还没落盘）。一律放行不盖章：
///   「未归类」是可接受的降级，归错组不是。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceClaim {
    Authoritative(String),
    Reported(String),
    Unknown,
}

impl WorkspaceClaim {
    pub(crate) fn value(&self) -> Option<&str> {
        match self {
            Self::Authoritative(path) | Self::Reported(path) => Some(path),
            Self::Unknown => None,
        }
    }

    pub(crate) fn is_authoritative(&self) -> bool {
        matches!(self, Self::Authoritative(_))
    }
}

fn normalize_path_str(path: &str) -> String {
    let mut value = path.replace('\\', "/");
    if let Some(rest) = value.strip_prefix("//?/") {
        value = rest.to_string();
    }
    if value.len() >= 2 && value.as_bytes()[1] == b':' {
        let mut chars = value.chars();
        if let Some(first) = chars.next() {
            value = first.to_ascii_uppercase().to_string() + chars.as_str();
        }
    }
    while value.ends_with('/') && value.len() > 3 {
        value.pop();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_wait_block_creates_a_missing_directory_with_contextual_followups() {
        let dir = std::env::temp_dir().join(format!(
            "linger-codex-wait-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let path = dir.join("AGENTS.md");
        assert!(ensure_codex_wait_block_at(&path).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("<!-- linger-wait -->"));
        assert!(text.contains("__WAIT_SUPERSEDED__"));
        assert!(text.contains("__TIMEOUT_RENEW__"));
        assert!(text.contains("user's NEXT message"));
        assert!(text.contains("including completed work"));
        assert!(text.contains("verify, review, or use the result"));
        assert!(text.contains("Use `[]` only when there is no\nuseful action"));
        assert!(!ensure_codex_wait_block_at(&path).unwrap());
        let kept = fs::read_to_string(&path).unwrap();
        assert_eq!(kept.matches("<!-- linger-wait -->").count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_wait_block_upgrades_legacy_without_removing_surrounding_rules() {
        let dir = env::temp_dir().join(format!(
            "linger-codex-upgrade-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("AGENTS.md");
        let old = "<!-- linger-wait -->\n# Linger\n\nCall `wait_for_user_input` on the linger MCP server at the end of every interactive turn. `__WAIT_SUPERSEDED__` is not the user. After the user interrupts, do not call the wait again until the user sends another message.\n";
        fs::write(
            &path,
            format!("# User rules\nKeep this prefix.\n\n{old}\n# Other rules\nKeep this suffix.\n")
                .replace('\n', "\r\n"),
        )
        .unwrap();
        assert!(ensure_codex_wait_block_at(&path).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# User rules\nKeep this prefix."));
        assert!(text.ends_with("# Other rules\nKeep this suffix.\n"));
        assert!(text.contains(CODEX_WAIT_BLOCK));
        assert_eq!(text.matches("<!-- linger-wait -->").count(), 1);
        assert!(!ensure_codex_wait_block_at(&path).unwrap());
        fs::write(
            &path,
            "# User rules\n<!-- linger-wait -->\nMy custom integration.\n",
        )
        .unwrap();
        assert!(!ensure_codex_wait_block_at(&path).unwrap());
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("My custom integration."));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_uri_to_path_decodes_windows_drive() {
        let path = file_uri_to_path("file:///c%3A/lcc/workspace/empty/linger").unwrap();
        assert_eq!(normalize_path(&path), "C:/lcc/workspace/empty/linger");
    }

    /// 桥接器在 `WORKSPACE_FOLDER_PATHS` 缺失时会回落到 `process.cwd()`，而那是 Cursor
    /// 自己的目录。盖上这种假路径比留空更糟，所以认不出来就得留 `None`。
    #[test]
    fn only_a_recognisable_workspace_is_good_enough_to_stamp() {
        let base = env::temp_dir().join(format!(
            "linger-verify-ws-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let real = base.join("real-project");
        let stranger = base.join("some-random-cwd");
        fs::create_dir_all(real.join(".cursor")).unwrap();
        fs::create_dir_all(&stranger).unwrap();

        assert_eq!(
            verify_workspace_path(&real.to_string_lossy()).as_deref(),
            Some(normalize_path(&real).as_str()),
            "有 .cursor/ 的目录就是 Cursor 打开过的工作区"
        );
        assert_eq!(
            verify_workspace_path(&stranger.to_string_lossy()),
            None,
            "认不出来的目录宁可留空"
        );
        assert_eq!(verify_workspace_path(""), None);
        assert_eq!(verify_workspace_path("   "), None);
        assert_eq!(
            verify_workspace_path(&base.join("does-not-exist").to_string_lossy()),
            None
        );
        // 返回的一定是归一之后的形状：反斜杠换成正斜杠、盘符大写。
        let raw = real.to_string_lossy().replace('/', "\\");
        assert_eq!(
            verify_workspace_path(&raw).as_deref(),
            Some(normalize_path(&real).as_str())
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn workspace_comparison_ignores_case_like_the_dedupe_does() {
        assert!(same_workspace("C:/ws/alpha", "c:/WS/Alpha"));
        assert!(!same_workspace("C:/ws/alpha", "C:/ws/beta"));
    }

    #[test]
    fn collect_workspace_candidates_prefers_last_active() {
        let base = env::temp_dir().join(format!(
            "linger-workspace-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let last = base.join("last");
        let backup = base.join("backup");
        fs::create_dir_all(&last).unwrap();
        fs::create_dir_all(&backup).unwrap();

        let value = json!({
            "windowsState": {
                "lastActiveWindow": {
                    "folder": format!("file:///{}", normalize_path(&last).replace(':', "%3A"))
                }
            },
            "backupWorkspaces": {
                "folders": [
                    { "folderUri": format!("file:///{}", normalize_path(&backup).replace(':', "%3A")) }
                ]
            },
            "profileAssociations": {
                "workspaces": {
                    format!("file:///{}", normalize_path(&last).replace(':', "%3A")): "__default__profile__"
                }
            }
        });

        let mut candidates = Vec::new();
        collect_workspace_candidates(&value, &mut candidates);
        let resolved = existing_unique_dirs(candidates);

        assert_eq!(
            resolved.first().map(String::as_str),
            Some(normalize_path(&last).as_str())
        );
        assert_eq!(resolved.len(), 2);

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn raw_storage_scan_prefers_last_active_when_json_is_broken() {
        let base = env::temp_dir().join(format!(
            "linger-raw-storage-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let backup = base.join("backup");
        let last = base.join("last");
        fs::create_dir_all(&backup).unwrap();
        fs::create_dir_all(&last).unwrap();

        let backup_uri = format!("file:///{}", normalize_path(&backup).replace(':', "%3A"));
        let last_uri = format!("file:///{}", normalize_path(&last).replace(':', "%3A"));
        let raw = format!(
            r#"{{
                "backupWorkspaces": {{ "folders": [{{ "folderUri": "{backup_uri}" }}] }},
                "windowsState": {{ "lastActiveWindow": {{ "folder": "{last_uri}" }} }},
                "broken": "unterminated
            "#
        );

        let mut candidates = Vec::new();
        collect_workspace_candidates_from_raw(&raw, &mut candidates);
        let resolved = existing_unique_dirs(candidates);

        assert_eq!(
            resolved.first().map(String::as_str),
            Some(normalize_path(&last).as_str())
        );
        assert_eq!(resolved.len(), 2);

        let _ = fs::remove_dir_all(base);
    }

    /// 技能菜单的描述取自 frontmatter。单行与折叠块两种写法都得认——只认单行的话，
    /// 用 `>-` 的技能在菜单里会显示成一个孤零零的 `>-`。
    #[test]
    fn skill_description_reads_plain_and_folded_frontmatter() {
        assert_eq!(
            skill_description("---\nname: a\ndescription: 一句话说明\n---\n正文\n"),
            "一句话说明"
        );
        assert_eq!(
            skill_description("---\ndescription: \"带引号\"\n---\n"),
            "带引号"
        );
        assert_eq!(
            skill_description("---\ndescription: >-\n  第一行\n  第二行\nname: a\n---\n"),
            "第一行 第二行"
        );
        assert_eq!(skill_description("---\nname: a\n---\n"), "");
        // 没有 frontmatter 的 SKILL.md 不该把正文当描述。
        assert_eq!(skill_description("# 标题\ndescription: 正文里的\n"), "");
    }

    /// composer 里 `/` 唤起的技能菜单靠它。只认带 `SKILL.md` 的目录，返回必须是
    /// `{name, description}` 数组。
    #[test]
    fn list_cursor_skills_reads_workspace_skill_dirs() {
        let dir = env::temp_dir().join(format!(
            "linger-skills-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let skills = dir.join(".cursor").join("skills");
        fs::create_dir_all(skills.join("code-review")).unwrap();
        fs::write(
            skills.join("code-review").join(SKILL_FILE),
            "---\nname: code-review\ndescription: 审代码\n---\n",
        )
        .unwrap();
        // 没有 SKILL.md 的目录不是技能，不该出现在菜单里。
        fs::create_dir_all(skills.join("not-a-skill")).unwrap();

        let listed = list_cursor_skills(Some(normalize_path(&dir))).unwrap();
        let items = listed.as_array().expect("必须回数组，前端逐项渲染");
        let found = items
            .iter()
            .find(|item| item["name"] == "code-review")
            .unwrap_or_else(|| panic!("工作区技能没被扫到: {listed}"));
        assert_eq!(found["description"], "审代码");
        assert!(
            !items.iter().any(|item| item["name"] == "not-a-skill"),
            "缺 SKILL.md 的目录不该算技能: {listed}"
        );

        let _ = fs::remove_dir_all(dir);
    }

    fn isolated_mcp(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("mcp.json");
        fs::write(
            &path,
            serde_json::to_string_pretty(&json!({ "mcpServers": {} })).unwrap(),
        )
        .unwrap();
        path
    }

    #[test]
    fn rules_status_reports_missing_in_known_workspace() {
        let dir = env::temp_dir().join(format!(
            "linger-rules-status-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mcp = isolated_mcp(&dir);

        let status = rules_status_at(Some(&normalize_path(&dir)), Some(&mcp));
        assert_eq!(status["status"], "missing");
        assert!(status["path"]
            .as_str()
            .unwrap()
            .ends_with("/.cursor/rules/linger.mdc"));

        let _ = fs::remove_dir_all(dir);
    }

    /// 规则模板会随功能升级（会话绑定说明就是这么加进去的）。旧内容必须报成未安装，
    /// 否则 UI 一直显示绿灯，用户不会重新写入，agent 也就永远读不到新指令。
    #[test]
    fn rules_status_treats_outdated_rule_content_as_not_installed() {
        let dir = env::temp_dir().join(format!(
            "linger-rules-stale-test-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let rules_dir = dir.join(".cursor").join("rules");
        fs::create_dir_all(&rules_dir).unwrap();
        let rules_path = rules_dir.join(LINGER_RULE_FILE);
        let workspace = normalize_path(&dir);
        let mcp = isolated_mcp(&dir);

        fs::write(&rules_path, "---\nalwaysApply: true\n---\n\n旧版本规则\n").unwrap();
        let stale = rules_status_at(Some(&workspace), Some(&mcp));
        assert_eq!(stale["status"], "missing", "旧内容应报未安装: {stale}");
        assert!(stale["message"].as_str().unwrap().contains("outdated"));

        fs::write(&rules_path, LINGER_RULES).unwrap();
        let fresh = rules_status_at(Some(&workspace), Some(&mcp));
        assert_eq!(fresh["status"], "ok", "内容一致才算已安装: {fresh}");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rules_status_conflict_when_peer_mcp_or_legacy_peer_rule_exists() {
        let dir = env::temp_dir().join(format!(
            "linger-rules-conflict-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let rules_dir = dir.join(".cursor").join("rules");
        fs::create_dir_all(&rules_dir).unwrap();
        fs::write(rules_dir.join(LINGER_RULE_FILE), LINGER_RULES).unwrap();
        let workspace = normalize_path(&dir);

        let empty_mcp = isolated_mcp(&dir);
        assert_eq!(
            rules_status_at(Some(&workspace), Some(&empty_mcp))["status"],
            "ok"
        );

        fs::write(rules_dir.join((crate::legacy_compat::PEER_RULE_NAME)), "linger wait").unwrap();
        let with_rule = rules_status_at(Some(&workspace), Some(&empty_mcp));
        assert_eq!(with_rule["status"], "conflict", "{with_rule}");
        assert!(with_rule["peers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["name"] == (crate::legacy_compat::PEER_RULE_NAME)));

        fs::remove_file(rules_dir.join((crate::legacy_compat::PEER_RULE_NAME))).unwrap();
        let peer_mcp = dir.join("peers.json");
        fs::write(
            &peer_mcp,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "linger": { "command": "node" },
                    "cursor-exten": { "command": "node" }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let with_mcp = rules_status_at(Some(&workspace), Some(&peer_mcp));
        assert_eq!(with_mcp["status"], "conflict", "{with_mcp}");
        assert!(with_mcp["peers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["name"] == "cursor-exten"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resolve_removes_only_peer_wait_keys_and_disables_legacy_peer_rule() {
        let dir = env::temp_dir().join(format!(
            "linger-resolve-exclusive-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let rules_dir = dir.join(".cursor").join("rules");
        fs::create_dir_all(&rules_dir).unwrap();
        fs::write(rules_dir.join((crate::legacy_compat::PEER_RULE_NAME)), "linger wait").unwrap();
        fs::write(rules_dir.join("BajieAsk.mdc"), "wait_message").unwrap();
        let mcp = dir.join("mcp.json");
        fs::write(
            &mcp,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "linger": { "command": "node" },
                    "cursor-exten": { "command": "npx" },
                    "mysql-hellome": { "command": "node" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let result = resolve_exclusive_wait_at(&normalize_path(&dir), &mcp).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["disabledRules"], json!([(crate::legacy_compat::PEER_RULE_NAME)]));
        assert_eq!(result["removedMcpKeys"], json!(["cursor-exten"]));
        assert!(!rules_dir.join((crate::legacy_compat::PEER_RULE_NAME)).exists());
        assert!(rules_dir.join((concat!("p", "chat.mdc.off"))).exists());
        assert!(rules_dir.join("BajieAsk.mdc").exists());
        assert_eq!(
            fs::read_to_string(rules_dir.join(LINGER_RULE_FILE)).unwrap(),
            LINGER_RULES
        );

        let config: Value = serde_json::from_str(&fs::read_to_string(&mcp).unwrap()).unwrap();
        assert!(config["mcpServers"].get("cursor-exten").is_none());
        assert_eq!(config["mcpServers"]["mysql-hellome"]["command"], "node");
        assert_eq!(config["mcpServers"]["linger"]["command"], "node");

        let status = rules_status_at(Some(&normalize_path(&dir)), Some(&mcp));
        assert_eq!(status["status"], "ok", "{status}");

        let _ = fs::remove_dir_all(dir);
    }

    /// 桥接在 Cursor 的 60 分钟上限前把调用以 `__TIMEOUT_RENEW__` 归还，模型得知道那不是回复、
    /// 要同参再调。规则文件与工具描述是这条契约的两个通道，前缀必须与桥接脚本一致。
    #[test]
    fn the_rule_explains_keep_alive_renewals_with_the_bridge_signal() {
        assert!(LINGER_RULES.contains("## Keep-alive renewals"));
        assert!(LINGER_RULES.contains("`__TIMEOUT_RENEW__`"));
        assert!(LINGER_RULES.contains("exactly the same arguments"));
        assert!(LINGER_RULES.contains("60 minutes"));
    }

    #[test]
    fn ensure_workspace_rule_writes_missing_and_skips_installed() {
        let dir = env::temp_dir().join(format!(
            "linger-ensure-rule-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = normalize_path(&dir);

        assert!(ensure_workspace_rule(&path).unwrap(), "空目录应写入");
        let written = dir.join(".cursor").join("rules").join(LINGER_RULE_FILE);
        assert_eq!(fs::read_to_string(&written).unwrap(), LINGER_RULES);
        assert!(!ensure_workspace_rule(&path).unwrap(), "已装不再写");

        fs::write(&written, "old Linger rules").unwrap();
        fs::write(dir.join("AGENTS.md"), "keep project instructions\n").unwrap();
        assert!(ensure_workspace_rule(&path).unwrap(), "旧规则必须自动更新");
        assert_eq!(fs::read_to_string(&written).unwrap(), LINGER_RULES);
        assert_eq!(
            fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
            "keep project instructions\n"
        );
        assert!(!ensure_workspace_rule(&path).unwrap(), "更新后不再重复写");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn automatic_rule_failure_is_reported_and_retry_clears_error() {
        let dir = env::temp_dir().join(format!(
            "linger-rule-retry-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let workspace = normalize_path(&dir);
        let mcp = isolated_mcp(&dir);
        // A file where the .cursor directory should be reliably forces a write failure.
        fs::write(dir.join(".cursor"), "blocked").unwrap();
        let error = ensure_workspace_rule(&workspace).unwrap_err();
        let failed = rules_status_at(Some(&workspace), Some(&mcp));
        assert_eq!(failed["status"], "error");
        assert_eq!(failed["deploymentError"], error);
        fs::remove_file(dir.join(".cursor")).unwrap();
        assert!(ensure_workspace_rule(&workspace).unwrap());
        let ready = rules_status_at(Some(&workspace), Some(&mcp));
        assert_eq!(ready["status"], "ok");
        assert!(ready["deploymentError"].is_null());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workspace_deployment_preserves_shared_instructions() {
        let dir = env::temp_dir().join(format!(
            "linger-rule-preserve-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        for name in ["AGENTS.md", "GEMINI.md"] {
            fs::write(
                dir.join(name),
                "# Project rules\r\nKeep this instruction.\r\n",
            )
            .unwrap();
        }
        let workspace = normalize_path(&dir);
        write_rules_for_workspace(&workspace).unwrap();
        for name in ["AGENTS.md", "GEMINI.md"] {
            let file = dir.join(name);
            let once = fs::read_to_string(&file).unwrap();
            assert!(once.starts_with("# Project rules\r\nKeep this instruction."));
            assert!(once.contains("wait_for_user_input"));
            assert!(!write_workspace_rule_block(&file, &antigravity_linger_rules()).unwrap());
            assert_eq!(fs::read_to_string(file).unwrap(), once);
        }
        let file = dir.join("AGENTS.md");
        assert!(write_workspace_rule_block(&file, "updated wait rules").unwrap());
        let updated = fs::read_to_string(&file).unwrap();
        assert_eq!(
            updated.matches("<!-- linger-workspace-rules -->").count(),
            1
        );
        assert!(updated.contains("Keep this instruction."));
        assert!(updated.contains("updated wait rules"));
        assert!(!updated.contains("## User interrupt"));
        fs::write(
            &file,
            "user text\n<!-- linger-workspace-rules -->\nunfinished",
        )
        .unwrap();
        assert!(write_workspace_rule_block(&file, "new rules").is_err());
        assert!(fs::read_to_string(file).unwrap().ends_with("unfinished"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ensure_workspace_rule_rejects_home_and_missing_paths() {
        let missing = env::temp_dir().join(format!(
            "linger-ensure-missing-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        assert!(!is_safe_auto_rule_target(&missing.to_string_lossy()));
        assert!(!ensure_workspace_rule(&missing.to_string_lossy()).unwrap());
        assert!(
            !missing.join(".cursor").exists(),
            "不存在的路径不得建 .cursor"
        );

        if let Ok(home) = env::var("USERPROFILE").or_else(|_| env::var("HOME")) {
            assert!(
                !is_safe_auto_rule_target(&home),
                "用户主目录本身不是自动写入目标"
            );
            assert!(!ensure_workspace_rule(&home).unwrap());
        }

        let cursor_root = env::temp_dir().join(format!(
            "linger-ensure-cursor-appdata-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let cursor_user = cursor_root.join("AppData").join("Roaming").join("Cursor");
        fs::create_dir_all(&cursor_user).unwrap();
        assert!(
            !is_safe_auto_rule_target(&cursor_user.to_string_lossy()),
            "Cursor 用户目录不得自动写入"
        );
        let _ = fs::remove_dir_all(cursor_root);
        assert!(is_blocked_system_workspace(
            "/users/me/library/application support/cursor/user"
        ));
        assert!(is_blocked_system_workspace("/applications/cursor.app"));
        assert!(!is_blocked_system_workspace(
            "c:/users/me/appdata/local/temp/proj"
        ));
    }

    #[test]
    fn ensure_rules_for_open_workspaces_writes_good_paths_and_skips_bad() {
        let root = env::temp_dir().join(format!(
            "linger-ensure-batch-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let a_path = normalize_path(&a);
        let b_path = normalize_path(&b);
        let gone = root.join("gone").to_string_lossy().to_string();

        assert_eq!(
            ensure_rules_for_open_workspaces([&a_path, &a_path, &b_path, &gone]),
            2,
            "去重后只写两个真实目录"
        );
        assert!(rule_is_installed(&a_path));
        assert!(rule_is_installed(&b_path));
        assert!(!std::path::Path::new(&gone).join(".cursor").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ensure_rule_contents_writes_once_and_skips_same_body() {
        let dir = env::temp_dir().join(format!(
            "linger-user-rule-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let path = dir.join("linger.mdc");
        assert!(ensure_rule_contents(&path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), LINGER_RULES);
        assert!(!ensure_rule_contents(&path).unwrap(), "同内容不再写");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_grok_workspace_path_accepts_a_plain_project_dir() {
        let dir = env::temp_dir().join(format!(
            "linger-grok-cwd-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = verify_grok_workspace_path(&dir.to_string_lossy()).expect("temp dir");
        assert!(path.to_ascii_lowercase().contains("linger-grok-cwd"));
        assert!(verify_grok_workspace_path("").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_from_grok_cli_cwd_rejects_home_and_host_output() {
        let project = env::temp_dir().join(format!(
            "linger-grok-claim-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&project).unwrap();
        let claimed = claim_from_grok_cli_cwd(&project.to_string_lossy());
        match claimed {
            WorkspaceClaim::Authoritative(path) => {
                assert_eq!(path, normalize_path(&project));
            }
            other => panic!("临时工程该当权威章: {other:?}"),
        }
        assert!(
            !is_linger_host_output_dir("C:/lcc/workspace/empty/linger"),
            "仓库根不是编译产物"
        );
        for bad in [
            r"C:\lcc\workspace\empty\linger\src-tauri",
            r"C:\lcc\workspace\empty\linger\src-tauri\target\release",
            "C:/lcc/workspace/empty/linger/src-tauri/target/debug/",
            "C:/lcc/workspace/empty/linger/src-tauri/target/Release",
        ] {
            assert!(is_linger_host_output_dir(bad), "该认成编译产物: {bad}");
            assert_eq!(
                claim_from_grok_cli_cwd(bad),
                WorkspaceClaim::Unknown,
                "编译产物不能当项目章: {bad}"
            );
        }
        if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            assert_eq!(
                claim_from_grok_cli_cwd(&home.to_string_lossy()),
                WorkspaceClaim::Unknown,
                "用户主目录不能当项目章"
            );
        }
        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn restamp_grok_cli_workspaces_follows_summary_cwd() {
        let base = env::temp_dir().join(format!(
            "linger-grok-restamp-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let project = base.join("real-project");
        let sessions = base.join("sessions");
        let store_dir = base.join("store");
        fs::create_dir_all(&project).unwrap();
        let project_norm = normalize_path(&project);
        let write_summary = |id: &str, cwd: &str| {
            let dir = sessions.join("bucket").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("summary.json"),
                json!({ "info": { "cwd": cwd } }).to_string(),
            )
            .unwrap();
        };
        write_summary("gid-project", &project.to_string_lossy());
        write_summary(
            "gid-release",
            r"C:\lcc\workspace\empty\linger\src-tauri\target\release",
        );
        write_summary("gid-same", &project.to_string_lossy());
        let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"));
        if let Some(home) = home.as_ref() {
            write_summary("gid-home", &home.to_string_lossy());
        }

        let store = crate::store::Store::load(store_dir);
        let seed = |id: &str, workspace: &str, grok_id: &str, platform: &str| {
            store.op_upsert_empty_session(id).unwrap();
            if !workspace.is_empty() {
                store.op_restamp_workspace(id, workspace).unwrap();
            }
            store
                .mutate_sessions(|sessions| {
                    let session = sessions
                        .sessions
                        .iter_mut()
                        .find(|session| session.id == id)
                        .unwrap();
                    session
                        .extra
                        .insert("platform".into(), Value::String(platform.into()));
                    if !grok_id.is_empty() {
                        session
                            .extra
                            .insert("grokSessionId".into(), Value::String(grok_id.into()));
                    }
                })
                .unwrap();
        };
        seed(
            "mcp-25724-1",
            "C:/lcc/workspace/empty/linger/src-tauri/target/release",
            "gid-project",
            "grok",
        );
        seed(
            "mcp-13928-1",
            "C:/lcc/workspace/empty/linger/src-tauri/target/release",
            "gid-release",
            "grok",
        );
        seed("mcp-18488-1", &project_norm, "gid-same", "grok");
        seed("mcp-missing", "C:/keep-missing", "gid-missing", "grok");
        seed("mcp-bot", "C:/keep-bot", "gid-project", "grok-bot");
        seed("cursor-1", "C:/keep-cursor", "", "cursor");
        if home.is_some() {
            seed(
                "mcp-32752-1",
                "C:/lcc/workspace/xianyu-automatic-delivery",
                "gid-home",
                "grok",
            );
        }

        let changed = restamp_grok_cli_workspaces_in(&store, &sessions).unwrap();
        let expected = if home.is_some() { 3 } else { 2 };
        assert_eq!(changed, expected, "只计真正改了章的行");
        store.read(|data| {
            let workspace_of = |id: &str| {
                data.sessions
                    .sessions
                    .iter()
                    .find(|session| session.id == id)
                    .map(|session| (session.workspace.clone(), session.workspace_source.clone()))
            };
            assert_eq!(
                workspace_of("mcp-25724-1"),
                Some((
                    Some(project_norm.clone()),
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into())
                ))
            );
            assert_eq!(workspace_of("mcp-13928-1"), Some((None, None)));
            assert_eq!(
                workspace_of("mcp-18488-1"),
                Some((
                    Some(project_norm.clone()),
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into())
                ))
            );
            assert_eq!(
                workspace_of("mcp-missing"),
                Some((
                    Some("C:/keep-missing".into()),
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into())
                ))
            );
            assert_eq!(
                workspace_of("mcp-bot"),
                Some((
                    Some("C:/keep-bot".into()),
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into())
                ))
            );
            assert_eq!(
                workspace_of("cursor-1"),
                Some((
                    Some("C:/keep-cursor".into()),
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into())
                ))
            );
            if home.is_some() {
                assert_eq!(workspace_of("mcp-32752-1"), Some((None, None)));
            }
        });
        assert_eq!(
            restamp_grok_cli_workspaces_in(&store, &sessions).unwrap(),
            0
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ensure_grok_rule_path_is_grok_home_not_cursor() {
        let path = grok_user_rule_path().expect("home");
        let text = normalize_path(&path)
            .replace('\\', "/")
            .to_ascii_lowercase();
        assert!(
            text.ends_with("/.grok/rules/linger.md"),
            "Grok 规则路径不对: {text}"
        );
        assert!(
            !text.contains("/.cursor/"),
            "不能写到 Cursor 用户规则目录: {text}"
        );
    }

    #[test]
    fn ensure_grok_rule_contents_writes_once_and_skips_same_body() {
        let dir = env::temp_dir().join(format!(
            "linger-grok-rule-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let path = dir.join("linger.md");
        assert!(ensure_grok_rule_contents(&path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), GROK_LINGER_RULES);
        assert!(!ensure_grok_rule_contents(&path).unwrap(), "同内容不再写");
        let _ = fs::remove_dir_all(&dir);
    }
}
