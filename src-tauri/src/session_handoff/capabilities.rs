use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::types::*;
use crate::store::Session;
use crate::wait::WaitState;

pub const GROUP_ORDER: &[(&str, &str)] = &[
    ("chatgpt", "ChatGPT"),
    ("cursor", "Cursor"),
    ("grok", "Grok CLI"),
    ("grok-bot", "Grok Bot"),
    ("claude", "Claude Code"),
    ("antigravity", "Antigravity"),
    ("kiro", "Kiro"),
];

pub fn group_meta(engine: &str) -> (&'static str, &'static str) {
    match engine {
        "chatgpt" => ("chatgpt", "ChatGPT"),
        "cursor" => ("cursor", "Cursor"),
        "grok" => ("grok", "Grok CLI"),
        "grok-bot" => ("grok-bot", "Grok Bot"),
        "claude" => ("claude", "Claude Code"),
        "antigravity" => ("antigravity", "Antigravity"),
        "kiro" | "kiro-ide" => ("kiro", "Kiro"),
        _ => ("cursor", "Cursor"),
    }
}

pub fn engine_label(engine: &str, silent: bool) -> &'static str {
    match engine {
        "chatgpt" if silent => "ChatGPT 静默后台",
        "chatgpt" => "ChatGPT 桌面版",
        "cursor" => "Cursor",
        "grok" => "Grok CLI",
        "grok-bot" => "Grok Bot",
        "claude" => "Claude Code",
        "antigravity" => "Antigravity",
        "kiro" => "Kiro CLI",
        "kiro-ide" => "Kiro IDE",
        _ => "Cursor",
    }
}

fn raw_platform(session: &Session) -> Option<&str> {
    session
        .extra
        .get("platform")
        .and_then(Value::as_str)
        .or_else(|| {
            session
                .extra
                .get("extra")
                .and_then(|extra| extra.get("platform").or_else(|| extra.get("Platform")))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            session.payload.as_ref().and_then(|payload| {
                payload
                    .extra
                    .get("platform")
                    .or_else(|| payload.extra.get("Platform"))
                    .and_then(Value::as_str)
            })
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 精确识别会话所属的引擎，兼容 `kiro-ide`、`grok-bot` 以及旧版 `mcp-*` + `platform` 元数据。
pub fn detect_engine(session: &Session) -> &'static str {
    let id = session.id.to_ascii_lowercase();
    if id.starts_with(crate::platforms::kiro_ide::PREFIX) {
        return "kiro-ide";
    }
    if id.starts_with(crate::platforms::grok_bot::GROK_BOT_SESSION_PREFIX) {
        return "grok-bot";
    }
    if id.starts_with("grok-") {
        return "grok";
    }
    if id.starts_with("chatgpt-") {
        return "chatgpt";
    }
    if id.starts_with("claude-") {
        return "claude";
    }
    if id.starts_with("kiro-") {
        return "kiro";
    }
    if id.starts_with("antigravity-") {
        return "antigravity";
    }
    match raw_platform(session) {
        Some("kiro-ide") => "kiro-ide",
        Some("kiro") => "kiro",
        Some("grok-bot") => "grok-bot",
        Some("grok") => "grok",
        Some("chatgpt") => "chatgpt",
        Some("claude") => "claude",
        Some("antigravity") => "antigravity",
        _ => "cursor",
    }
}

pub fn session_is_silent_chatgpt(session: &Session) -> bool {
    detect_engine(session) == "chatgpt"
        && session
            .extra
            .get("chatgptTransport")
            .and_then(Value::as_str)
            == Some("silent")
}

pub fn session_workspace(session: &Session) -> Option<String> {
    session
        .workspace
        .as_deref()
        .or_else(|| session.extra.get("cwd").and_then(Value::as_str))
        .or_else(|| session.extra.get("projectPath").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path_str(s))
}

pub fn capabilities_for_engine(
    engine: &str,
    has_workspace: bool,
    silent: bool,
) -> ClientCapabilities {
    let (group_id, group_label) = group_meta(engine);
    let label = engine_label(engine, silent).to_string();
    match engine {
        "cursor" => ClientCapabilities {
            engine: "cursor".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::McpWait,
            reply_channel: ReplyChannel::McpWait,
            file_access: FileAccess::AnyLocal,
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWait,
            transcript_reader: TranscriptReaderKind::CursorSqlite,
            requires_workspace_rules: true,
            is_silent: false,
        },
        "chatgpt" => ClientCapabilities {
            engine: "chatgpt".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::NativeTurn,
            reply_channel: ReplyChannel::Native,
            file_access: if has_workspace {
                FileAccess::Workspace
            } else {
                FileAccess::None
            },
            can_write_summary: true,
            summary_via_file: has_workspace,
            source_close: if silent {
                SourceClosePolicy::MarkOnly
            } else {
                SourceClosePolicy::CloseWaitIfPresent
            },
            transcript_reader: TranscriptReaderKind::ChatGptRollout,
            requires_workspace_rules: false,
            is_silent: silent,
        },
        "antigravity" => ClientCapabilities {
            engine: "antigravity".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::NativeTurn,
            reply_channel: ReplyChannel::NativeOrMcp,
            file_access: FileAccess::AnyLocal,
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWaitIfPresent,
            transcript_reader: TranscriptReaderKind::AntigravityJsonl,
            requires_workspace_rules: false,
            is_silent: false,
        },
        "claude" => ClientCapabilities {
            engine: "claude".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::CliResume,
            reply_channel: ReplyChannel::NativeOrMcp,
            file_access: FileAccess::AnyLocal,
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWaitIfPresent,
            transcript_reader: TranscriptReaderKind::ClaudeJsonl,
            requires_workspace_rules: false,
            is_silent: false,
        },
        "grok" => ClientCapabilities {
            engine: "grok".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::CliResume,
            reply_channel: ReplyChannel::NativeOrMcp,
            file_access: FileAccess::AnyLocal,
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWaitIfPresent,
            transcript_reader: TranscriptReaderKind::GrokUpdates,
            requires_workspace_rules: false,
            is_silent: false,
        },
        "grok-bot" => ClientCapabilities {
            engine: "grok-bot".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::NativeTurn,
            reply_channel: ReplyChannel::Native,
            file_access: if has_workspace {
                FileAccess::Workspace
            } else {
                FileAccess::None
            },
            can_write_summary: true,
            summary_via_file: has_workspace,
            source_close: SourceClosePolicy::MarkOnly,
            transcript_reader: TranscriptReaderKind::GrokBotCdp,
            requires_workspace_rules: false,
            is_silent: false,
        },
        "kiro" => ClientCapabilities {
            engine: "kiro".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::CliResume,
            reply_channel: ReplyChannel::Native,
            file_access: FileAccess::AnyLocal,
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWaitIfPresent,
            transcript_reader: TranscriptReaderKind::KiroLocal,
            requires_workspace_rules: false,
            is_silent: false,
        },
        "kiro-ide" => ClientCapabilities {
            engine: "kiro-ide".into(),
            label,
            group_id: group_id.into(),
            group_label: group_label.into(),
            delivery: DeliveryTransport::NativeTurn,
            reply_channel: ReplyChannel::Native,
            file_access: if has_workspace {
                FileAccess::Workspace
            } else {
                FileAccess::AnyLocal
            },
            can_write_summary: true,
            summary_via_file: true,
            source_close: SourceClosePolicy::CloseWaitIfPresent,
            transcript_reader: TranscriptReaderKind::KiroLocal,
            requires_workspace_rules: false,
            is_silent: false,
        },
        _ => capabilities_for_engine("cursor", has_workspace, false),
    }
}

pub fn capabilities_for_session(session: &Session) -> ClientCapabilities {
    let engine = detect_engine(session);
    let silent = session_is_silent_chatgpt(session);
    let has_workspace = session_workspace(session).is_some();
    capabilities_for_engine(engine, has_workspace, silent)
}

pub fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty() && raw.trim().starts_with('/') {
        "/".into()
    } else {
        trimmed.to_string()
    }
}

/// 判断 `child` 是否位于 `root` 目录之内（支持符号链接和大小写不敏感平台）。
pub fn path_is_within(child: &str, root: &str) -> bool {
    let child_path = Path::new(child);
    let root_path = Path::new(root);
    if let (Ok(c), Ok(r)) = (
        dunce::canonicalize(child_path),
        dunce::canonicalize(root_path),
    ) {
        return c == r || c.starts_with(&r);
    }
    let norm_child = normalize_path_str(child);
    let norm_root = normalize_path_str(root);
    if norm_root.is_empty() || norm_child.is_empty() {
        return false;
    }
    if cfg!(windows) || cfg!(target_os = "macos") {
        let c = norm_child.to_ascii_lowercase();
        let r = norm_root.to_ascii_lowercase();
        c == r || c.starts_with(&format!("{r}/"))
    } else {
        norm_child == norm_root || norm_child.starts_with(&format!("{norm_root}/"))
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn existing_file(path: PathBuf) -> Option<String> {
    path.is_file()
        .then(|| normalize_path_str(&path.to_string_lossy()))
}

/// 按目标客户端和目标工作区解析规则文件路径与门禁结果。
pub fn resolve_rules_for_target(
    engine: &str,
    target_workspace: Option<&str>,
    fallback_workspace: Option<&str>,
    check_default_mcp_peers: bool,
) -> RulesResolution {
    let ws = target_workspace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_workspace.map(str::trim).filter(|s| !s.is_empty()));

    match engine {
        "cursor" => {
            let Some(workspace) = ws else {
                return RulesResolution {
                    required: true,
                    status: "missing".into(),
                    path: None,
                    workspace: None,
                    reason: Some("目标 Cursor 会话未关联工作区，无法校验 Linger 规则".into()),
                    can_write_rules: false,
                };
            };
            let check = if check_default_mcp_peers {
                crate::commands::workspace::rules_status_for_workspace(Some(workspace))
            } else {
                crate::commands::workspace::rules_status_at(Some(workspace), None)
            };
            let status = check["status"].as_str().unwrap_or("missing").to_string();
            let path = check["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let normalized_ws = check["workspace"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| normalize_path_str(workspace));
            match status.as_str() {
                "ok" => RulesResolution {
                    required: true,
                    status,
                    path,
                    workspace: Some(normalized_ws),
                    reason: None,
                    can_write_rules: false,
                },
                "conflict" => RulesResolution {
                    required: true,
                    status,
                    path,
                    workspace: Some(normalized_ws),
                    reason: Some(
                        check["message"]
                            .as_str()
                            .unwrap_or("目标工作区存在同功能 wait MCP / 规则冲突")
                            .to_string(),
                    ),
                    can_write_rules: false,
                },
                _ => RulesResolution {
                    required: true,
                    status,
                    path,
                    workspace: Some(normalized_ws),
                    reason: Some("目标工作区缺少或需更新 Cursor Linger 规则".into()),
                    can_write_rules: Path::new(workspace).is_dir(),
                },
            }
        }
        "antigravity" => {
            let mut found = None;
            if let Some(workspace) = ws {
                let root = Path::new(workspace);
                found = existing_file(root.join(".agents").join("rules").join("linger.md"))
                    .or_else(|| existing_file(root.join("AGENTS.md")))
                    .or_else(|| existing_file(root.join("GEMINI.md")));
            }
            if found.is_none() {
                if let Some(home) = home_dir() {
                    found = existing_file(
                        home.join(".gemini")
                            .join("config")
                            .join("plugins")
                            .join("linger")
                            .join("rules")
                            .join("AGENTS.md"),
                    )
                    .or_else(|| {
                        existing_file(
                            home.join(".gemini")
                                .join("antigravity")
                                .join("rules")
                                .join("linger.md"),
                        )
                    });
                }
            }
            RulesResolution {
                required: false,
                status: if found.is_some() { "ok" } else { "optional" }.into(),
                path: found,
                workspace: ws.map(normalize_path_str),
                reason: None,
                can_write_rules: false,
            }
        }
        "grok" => {
            let found = crate::commands::workspace::grok_user_rule_path().and_then(existing_file);
            RulesResolution {
                required: false,
                status: if found.is_some() { "ok" } else { "optional" }.into(),
                path: found,
                workspace: ws.map(normalize_path_str),
                reason: None,
                can_write_rules: false,
            }
        }
        "claude" => {
            let found = home_dir()
                .and_then(|home| {
                    existing_file(home.join(".claude").join("rules").join("linger.md"))
                })
                .or_else(|| {
                    ws.and_then(|w| {
                        let root = Path::new(w);
                        existing_file(root.join("CLAUDE.md"))
                            .or_else(|| existing_file(root.join("AGENTS.md")))
                    })
                });
            RulesResolution {
                required: false,
                status: if found.is_some() { "ok" } else { "optional" }.into(),
                path: found,
                workspace: ws.map(normalize_path_str),
                reason: None,
                can_write_rules: false,
            }
        }
        _ => RulesResolution {
            required: false,
            status: "not_required".into(),
            path: None,
            workspace: ws.map(normalize_path_str),
            reason: None,
            can_write_rules: false,
        },
    }
}

/// 根据目标客户端的文件访问能力和固定导出目录决定使用文件引用还是内联发送。
pub fn resolve_delivery_format(
    caps: &ClientCapabilities,
    target_workspace: Option<&str>,
    export_dir: Option<&str>,
) -> (DeliveryFormat, String) {
    let dir = export_dir.map(str::trim).filter(|s| !s.is_empty());
    match caps.file_access {
        FileAccess::None => (
            DeliveryFormat::Inline,
            "目标客户端无法读取本机导出目录，上下文将直接内联发送".into(),
        ),
        FileAccess::AnyLocal => {
            if dir.is_some() {
                (
                    DeliveryFormat::FileRef,
                    "目标会话将读取固定导出目录中的交接文件".into(),
                )
            } else {
                (
                    DeliveryFormat::FileRef,
                    "确认后将交接文件保存到所选导出目录，目标会话按绝对路径读取".into(),
                )
            }
        }
        FileAccess::Workspace => match (dir, target_workspace) {
            (Some(export_dir), Some(ws)) if path_is_within(export_dir, ws) => (
                DeliveryFormat::FileRef,
                "导出目录位于目标项目目录内，目标会话将直接读取交接文件".into(),
            ),
            (Some(_), _) => (
                DeliveryFormat::Inline,
                "固定导出目录不在目标项目目录内，内容将改为内联发送（同时保留导出归档）".into(),
            ),
            (None, _) => (
                DeliveryFormat::Inline,
                "目标会话仅限读取自身项目目录，内容将改为内联发送".into(),
            ),
        },
    }
}

/// 评估当前环境中某个会话的占用/可用性（只读，不修改任何外部状态）。
pub struct AvailabilityContext<'a> {
    pub wait: &'a WaitState,
    pub active_handoff_sessions: &'a HashSet<String>,
    pub fallback_workspace: Option<&'a str>,
    pub export_dir: Option<&'a str>,
    pub chatgpt_signed_out: bool,
    pub grok_bot_account: Option<&'a str>,
    pub check_default_mcp_peers: bool,
}

pub fn session_runtime_status(wait: &WaitState, session: &Session) -> (&'static str, &'static str) {
    let engine = detect_engine(session);
    if engine == "grok-bot" {
        let bound = session
            .extra
            .get(crate::platforms::grok_bot::EXTRA_BOT_AGENT_ID)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !bound {
            return ("offline", "未绑定 Agent");
        }
        if wait.is_replying(&session.id) {
            return ("replying", "回复中");
        }
        return ("online", "就绪");
    }
    let has_wait = !wait.pending_request_ids(&session.id).is_empty()
        && !wait.only_parked_waits(&session.id);
    if has_wait {
        return ("online", "等待回复");
    }
    if wait.is_replying(&session.id) {
        return ("replying", "回复中");
    }
    if wait.blocks_new_wait(&session.id) {
        return ("stopped", "已停止");
    }
    match engine {
        "cursor" => ("offline", "离线"),
        _ => ("offline", "空闲"),
    }
}

pub fn check_session_blockers(
    ctx: &AvailabilityContext<'_>,
    session: &Session,
    as_target: bool,
) -> Option<String> {
    if !crate::session_list::visible(session, ctx.grok_bot_account) {
        return Some("会话在当前账号下不可见".into());
    }
    if crate::platforms::chatgpt_lifecycle::deleted(session)
        || crate::platforms::chatgpt_lifecycle::closed(session)
    {
        return Some("会话已关闭或已删除".into());
    }
    if ctx.active_handoff_sessions.contains(&session.id) {
        return Some("该会话已有进行中的转移任务".into());
    }
    if let Err(err) = crate::workflows::runtime::guard_send(&session.id) {
        return Some(if err.trim().is_empty() {
            "该会话正被工作流占用".into()
        } else {
            err
        });
    }
    if let Err(err) = crate::session_autonomy_runtime::guard_handoff(&session.id) {
        return Some(err);
    }
    if ctx.wait.has_structured_decision(&session.id) {
        return Some("会话存在待处理的决策卡，请先处理".into());
    }
    if session
        .extra
        .get("teamDecisionOnly")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Some("该会话仅用于团队决策，不能用于转移".into());
    }
    let engine = detect_engine(session);
    if engine == "grok-bot" {
        let bound = session
            .extra
            .get(crate::platforms::grok_bot::EXTRA_BOT_AGENT_ID)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !bound {
            return Some("Grok Bot 会话未绑定 Agent".into());
        }
    }
    if engine == "chatgpt" && ctx.chatgpt_signed_out {
        return Some("ChatGPT 账号未登录".into());
    }
    let _ = as_target;
    None
}

pub fn evaluate_target(ctx: &AvailabilityContext<'_>, session: &Session) -> TargetSessionInfo {
    let caps = capabilities_for_session(session);
    let ws = session_workspace(session);
    let rules = resolve_rules_for_target(
        &caps.engine,
        ws.as_deref(),
        ctx.fallback_workspace,
        ctx.check_default_mcp_peers,
    );
    let (delivery_format, delivery_note) =
        resolve_delivery_format(&caps, ws.as_deref(), ctx.export_dir);
    let (status_kind, base_status_text) = session_runtime_status(ctx.wait, session);

    let mut unavailable_reason = check_session_blockers(ctx, session, true);
    let mut can_write_rules = false;
    let mut fixable_rules_workspace = None;
    if unavailable_reason.is_none() && rules.required && rules.status != "ok" {
        unavailable_reason = rules
            .reason
            .clone()
            .or_else(|| Some("目标工作区 Linger 规则未就绪".into()));
        can_write_rules = rules.can_write_rules;
        if can_write_rules {
            fixable_rules_workspace = rules.workspace.clone();
        }
    }

    let has_active_wait = !ctx.wait.pending_request_ids(&session.id).is_empty()
        && !ctx.wait.only_parked_waits(&session.id);
    let queued_until_wait = (caps.delivery == DeliveryTransport::McpWait && !has_active_wait)
        || status_kind == "replying";
    let status_text = if unavailable_reason.is_some() {
        base_status_text.to_string()
    } else if caps.delivery == DeliveryTransport::McpWait && !has_active_wait {
        "离线（下次等待自动投递）".into()
    } else if status_kind == "replying" {
        "回复中（本轮结束后投递）".into()
    } else {
        base_status_text.to_string()
    };

    TargetSessionInfo {
        id: session.id.clone(),
        title: if session.title.trim().is_empty() {
            session.id.clone()
        } else {
            session.title.clone()
        },
        engine: caps.engine.clone(),
        engine_label: caps.label.clone(),
        group_id: caps.group_id.clone(),
        group_label: caps.group_label.clone(),
        workspace: ws,
        status_kind: status_kind.into(),
        status_text,
        available: unavailable_reason.is_none(),
        unavailable_reason,
        can_write_rules,
        fixable_rules_workspace,
        delivery_format,
        delivery_note,
        rules_path: rules.path,
        queued_until_wait,
        capabilities: caps,
    }
}

pub fn build_target_groups(
    ctx: &AvailabilityContext<'_>,
    sessions: &[Session],
    source_id: &str,
) -> Vec<TargetClientGroup> {
    let mut by_group: BTreeMap<String, Vec<TargetSessionInfo>> = BTreeMap::new();
    for session in sessions {
        if session.id == source_id {
            continue;
        }
        if !crate::session_list::visible(session, ctx.grok_bot_account) {
            continue;
        }
        if crate::platforms::chatgpt_lifecycle::deleted(session) {
            continue;
        }
        let info = evaluate_target(ctx, session);
        by_group
            .entry(info.group_id.clone())
            .or_default()
            .push(info);
    }

    let mut out = Vec::new();
    for &(group_id, group_label) in GROUP_ORDER {
        let Some(mut rows) = by_group.remove(group_id) else {
            continue;
        };
        // 可用的排前面；同样可用时，在线/等待回复优先。
        rows.sort_by_key(|row| {
            let rank = if !row.available {
                3
            } else if row.status_kind == "online" {
                0
            } else if row.status_kind == "replying" {
                1
            } else {
                2
            };
            (rank, row.title.to_lowercase())
        });
        let mut engines = Vec::new();
        for row in &rows {
            if !engines.contains(&row.engine) {
                engines.push(row.engine.clone());
            }
        }
        out.push(TargetClientGroup {
            id: group_id.into(),
            label: group_label.into(),
            engines,
            sessions: rows,
        });
    }
    for (group_id, rows) in by_group {
        let label = rows
            .first()
            .map(|r| r.group_label.clone())
            .unwrap_or_else(|| group_id.clone());
        let mut engines = Vec::new();
        for row in &rows {
            if !engines.contains(&row.engine) {
                engines.push(row.engine.clone());
            }
        }
        out.push(TargetClientGroup {
            id: group_id,
            label,
            engines,
            sessions: rows,
        });
    }
    out
}

pub fn evaluate_source_modes(
    session: &Session,
    caps: &ClientCapabilities,
    source_blocker: Option<&str>,
    has_native_transcript: bool,
) -> Vec<ModeAvailability> {
    let has_messages = session.messages.iter().any(|m| !m.body.trim().is_empty());
    let native_ok = source_blocker.is_none() && (has_native_transcript || has_messages);
    let native_reason = source_blocker.map(str::to_string).or_else(|| {
        (!has_native_transcript && !has_messages).then(|| "当前会话没有可整理的对话记录".into())
    });

    let local_ok = source_blocker.is_none() && has_messages;
    let local_reason = source_blocker
        .map(str::to_string)
        .or_else(|| (!has_messages).then(|| "当前会话没有可导出的本地消息".into()));

    let summary_ok = source_blocker.is_none() && caps.can_write_summary && has_messages;
    let summary_reason = source_blocker.map(str::to_string).or_else(|| {
        if !caps.can_write_summary {
            Some("当前客户端不支持先由助手写摘要".into())
        } else if !has_messages {
            Some("当前会话没有可总结的对话消息".into())
        } else {
            None
        }
    });

    let native_desc = format!(
        "优先从 {} 原生记录整理去敏后的可读上下文(.md)，读不到时自动回退 Linger 本地消息。",
        caps.label
    );
    let summary_desc = if caps.summary_via_file {
        "先请当前助手把总结报告写入固定目录的 .md，确认落盘后再仅携带摘要投递到目标会话。"
    } else {
        "先请当前助手输出结构化总结报告，本轮结束后由 Linger 归档并投递到目标会话。"
    };

    vec![
        ModeAvailability {
            mode: HandoffMode::NativeArchive,
            title: "整理源会话上下文并接续（离线·推荐）".into(),
            description: native_desc,
            available: native_ok,
            reason: native_reason,
            recommended: true,
        },
        ModeAvailability {
            mode: HandoffMode::ContextFile,
            title: "导出 Linger 对话上下文并接续（离线）".into(),
            description: "直接导出 Linger 本地保存的对话记录为 .md 后交接给目标会话。".into(),
            available: local_ok,
            reason: local_reason,
            recommended: false,
        },
        ModeAvailability {
            mode: HandoffMode::ContextFileSummarize,
            title: "先写摘要再转移（由当前助手总结）".into(),
            description: summary_desc.into(),
            available: summary_ok,
            reason: summary_reason,
            recommended: false,
        },
    ]
}

/// 单个客户端引擎的本机安装检测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInstallStatus {
    pub installed: bool,
    pub detail: Option<String>,
}

impl Default for ClientInstallStatus {
    fn default() -> Self {
        Self {
            installed: true,
            detail: None,
        }
    }
}

/// 评估「自动新建目标会话」时所需的宿主环境快照（纯数据，便于单测注入）。
#[derive(Debug, Clone)]
pub struct CreateEnvironment {
    pub installations: BTreeMap<String, ClientInstallStatus>,
    pub cursor_online_workspaces: Vec<String>,
    pub default_engines: BTreeMap<String, String>,
    pub grok_bot_agents: Vec<(String, String)>,
    pub grok_login_blocker: Option<String>,
    pub default_chatgpt_transport: String,
    pub enforce_workspace_dir_exists: bool,
}

impl Default for CreateEnvironment {
    fn default() -> Self {
        Self {
            installations: BTreeMap::new(),
            cursor_online_workspaces: Vec::new(),
            default_engines: BTreeMap::new(),
            grok_bot_agents: Vec::new(),
            grok_login_blocker: Some("未确认 Grok CLI 登录，请先在电脑上登录".into()),
            default_chatgpt_transport: "desktop".into(),
            enforce_workspace_dir_exists: true,
        }
    }
}

impl CreateEnvironment {
    pub fn from_live(store: &crate::store::Store, bridge: &crate::autochat::LingerBridge) -> Self {
        let mut env = Self::default();
        if let Ok(inv) = crate::commands::inventory_for_host(store) {
            if let Some(products) = inv.get("products").and_then(Value::as_array) {
                for product in products {
                    if let Some(variants) = product.get("variants").and_then(Value::as_array) {
                        for variant in variants {
                            let Some(engine) = variant.get("engine").and_then(Value::as_str) else {
                                continue;
                            };
                            let inst = &variant["installation"];
                            let status = inst["status"].as_str().unwrap_or("unknown");
                            let can_start = inst.get("canStart").and_then(Value::as_bool) != Some(false);
                            let installed = status == "detected" && can_start;
                            let detail = inst
                                .get("detail")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .or_else(|| match status {
                                    "notDetected" => Some("本机未检测到该客户端安装".into()),
                                    "unsupported" => Some("当前操作系统不支持该客户端".into()),
                                    "incomplete" => Some("客户端安装不完整".into()),
                                    _ => None,
                                });
                            env.installations.insert(
                                engine.to_string(),
                                ClientInstallStatus { installed, detail },
                            );
                        }
                    }
                }
            }
            if let Some(clients) = inv.get("sessionClients").and_then(Value::as_array) {
                for item in clients {
                    if let (Some(id), Some(def)) = (
                        item.get("id").and_then(Value::as_str),
                        item.get("defaultEngine").and_then(Value::as_str),
                    ) {
                        env.default_engines.insert(id.to_string(), def.to_string());
                    }
                }
            }
        }

        for row in bridge.client_summaries() {
            if let Some(path) = row
                .get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let norm = normalize_path_str(path);
                if !env.cursor_online_workspaces.iter().any(|p| p == &norm) {
                    env.cursor_online_workspaces.push(norm);
                }
            }
        }

        let (agents, _) = crate::platforms::grok_bot::resolve_agents();
        env.grok_bot_agents = agents
            .into_iter()
            .filter(|a| !a.id.trim().is_empty())
            .map(|a| {
                let name = if a.name.trim().is_empty() {
                    a.id.clone()
                } else {
                    a.name
                };
                (a.id, name)
            })
            .collect();

        env
    }

    pub fn probe_grok_login(&mut self, store: &crate::store::Store, fresh: bool) {
        if self.installations.get("grok").is_some_and(|status| status.installed) {
            self.grok_login_blocker = crate::platforms::grok::probe_handoff_account(store, fresh).err();
        }
    }

    pub fn install_blocker(&self, engine: &str, label: &str) -> Option<String> {
        let status = self.installations.get(engine)?;
        if status.installed {
            None
        } else {
            Some(
                status
                    .detail
                    .clone()
                    .unwrap_or_else(|| format!("本机未检测到 {label} 安装")),
            )
        }
    }

    pub fn has_cursor_window_for(&self, workspace: &str) -> bool {
        let key = crate::autochat::linger_bridge::normalize_group_key(workspace);
        if key.is_empty() {
            return false;
        }
        self.cursor_online_workspaces.iter().any(|candidate| {
            crate::autochat::linger_bridge::normalize_group_key(candidate) == key
                || same_file::is_same_file(candidate, workspace).unwrap_or(false)
        })
    }
}

fn workspace_display_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

/// 聚合「自动新建目标会话」可选的项目目录列表（源会话目录、活跃目录、Cursor 在线窗口目录、已有项目分组）。
pub fn collect_workspace_choices(
    sessions: &[Session],
    source_workspace: Option<&str>,
    fallback_workspace: Option<&str>,
    grok_bot_account: Option<&str>,
    env: &CreateEnvironment,
) -> Vec<WorkspaceChoice> {
    let mut out: Vec<WorkspaceChoice> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push = |raw: &str, source: &str| {
        let norm = normalize_path_str(raw);
        if norm.is_empty() {
            return;
        }
        let key = crate::autochat::linger_bridge::normalize_group_key(&norm);
        if key.is_empty() || !seen.insert(key) {
            return;
        }
        let has_cursor_window = env.has_cursor_window_for(&norm);
        out.push(WorkspaceChoice {
            name: workspace_display_name(&norm),
            path: norm,
            source: source.into(),
            has_cursor_window,
        });
    };

    if let Some(ws) = source_workspace {
        push(ws, "source");
    }
    if let Some(ws) = fallback_workspace {
        push(ws, "active");
    }
    for ws in &env.cursor_online_workspaces {
        push(ws, "cursor_window");
    }
    for session in sessions {
        if !crate::session_list::visible(session, grok_bot_account) {
            continue;
        }
        if crate::platforms::chatgpt_lifecycle::deleted(session) {
            continue;
        }
        if let Some(ws) = session_workspace(session) {
            push(&ws, "project");
        }
    }
    out
}

fn collect_grok_bot_agent_options(
    sessions: &[Session],
    grok_bot_account: Option<&str>,
    env: &CreateEnvironment,
) -> Vec<NewTargetAgentOption> {
    let mut existing_by_agent: BTreeMap<String, String> = BTreeMap::new();
    for session in sessions {
        if detect_engine(session) != "grok-bot" {
            continue;
        }
        if !crate::session_list::visible(session, grok_bot_account)
            || crate::platforms::chatgpt_lifecycle::deleted(session)
            || crate::platforms::chatgpt_lifecycle::closed(session)
        {
            continue;
        }
        if let Some(aid) = session
            .extra
            .get(crate::platforms::grok_bot::EXTRA_BOT_AGENT_ID)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            existing_by_agent
                .entry(aid.to_string())
                .or_insert_with(|| session.id.clone());
        }
    }
    env.grok_bot_agents
        .iter()
        .map(|(agent_id, name)| {
            let existing = existing_by_agent.get(agent_id).cloned();
            NewTargetAgentOption {
                agent_id: agent_id.clone(),
                name: name.clone(),
                has_existing_session: existing.is_some(),
                existing_session_id: existing,
            }
        })
        .collect()
}

fn check_workspace_for_engine(
    engine: &str,
    workspace: Option<&str>,
    env: &CreateEnvironment,
) -> Option<String> {
    if engine == "grok-bot" {
        return None;
    }
    let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some("请先选择目标项目目录".into());
    };
    if env.enforce_workspace_dir_exists && !Path::new(ws).is_dir() {
        return Some(format!("目标项目目录不存在：{ws}"));
    }
    if engine == "cursor" {
        if let Err(err) = crate::commands::reject_unsafe_cursor_workspace(ws) {
            return Some(err);
        }
        if !env.has_cursor_window_for(ws) {
            return Some("所选项目没有在线的 Cursor 窗口，请先在 Cursor 中打开该项目或切换已打开的目录".into());
        }
    }
    None
}

/// 校验并解析一个「自动新建目标会话」配置（`preview` 与 `start` 共同调用，保证前后端规则一致）。
#[derive(Debug, Clone)]
pub struct ValidatedCreateTarget {
    pub spec: TargetCreateSpec,
    pub capabilities: ClientCapabilities,
    pub delivery_format: DeliveryFormat,
    pub delivery_note: String,
    pub rules: RulesResolution,
    pub provisional_title: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

pub fn validate_create_spec(
    ctx: &AvailabilityContext<'_>,
    sessions: &[Session],
    env: &CreateEnvironment,
    raw_spec: TargetCreateSpec,
    default_workspace: Option<&str>,
) -> ValidatedCreateTarget {
    let mut spec = raw_spec.normalized();
    if spec.engine.is_empty() {
        spec.engine = "chatgpt".into();
    }
    if spec.engine == "chatgpt" && spec.transport.is_none() {
        spec.transport = Some(env.default_chatgpt_transport.clone());
    }
    if spec.engine != "grok-bot" && spec.workspace.is_none() {
        spec.workspace = default_workspace
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_path_str);
    }

    let silent = spec.is_silent_chatgpt();
    let ws_ref = spec.workspace.as_deref();
    let caps = capabilities_for_engine(&spec.engine, ws_ref.is_some(), silent);
    let rules = resolve_rules_for_target(
        &caps.engine,
        ws_ref,
        ctx.fallback_workspace,
        ctx.check_default_mcp_peers,
    );
    let (delivery_format, delivery_note) =
        resolve_delivery_format(&caps, ws_ref, ctx.export_dir);

    let mut unavailable_reason: Option<String> = None;

    if !matches!(
        spec.engine.as_str(),
        "chatgpt" | "cursor" | "grok" | "grok-bot" | "claude" | "antigravity" | "kiro" | "kiro-ide"
    ) {
        unavailable_reason = Some(format!("不支持自动新建目标客户端：{}", spec.engine));
    }

    if unavailable_reason.is_none() && spec.engine == "chatgpt" {
        if let Some(ref tr) = spec.transport {
            if !matches!(tr.as_str(), "desktop" | "silent") {
                unavailable_reason = Some(format!("无效的 ChatGPT 通道：{tr}"));
            }
        }
    }

    if unavailable_reason.is_none() {
        unavailable_reason = env.install_blocker(&spec.engine, &caps.label);
    }

    if unavailable_reason.is_none() && spec.engine == "grok" {
        unavailable_reason = env.grok_login_blocker.clone();
    }

    if unavailable_reason.is_none() && spec.engine == "grok" && spec.model.is_none() && spec.effort.is_some() {
        unavailable_reason = Some("请先选择 Grok 模型，再设置思考强度".into());
    }

    if unavailable_reason.is_none() && spec.engine == "chatgpt" && ctx.chatgpt_signed_out {
        unavailable_reason = Some("ChatGPT 账号未登录".into());
    }

    if unavailable_reason.is_none() {
        unavailable_reason = check_workspace_for_engine(&spec.engine, ws_ref, env);
    }

    // Cursor 新建会话会自动补写 .cursor/rules/linger.mdc，仅 MCP/规则冲突时阻断。
    if unavailable_reason.is_none() && spec.engine == "cursor" && rules.status == "conflict" {
        unavailable_reason = rules
            .reason
            .clone()
            .or_else(|| Some("目标工作区存在同功能 wait MCP / 规则冲突".into()));
    }

    if unavailable_reason.is_none() && spec.engine == "grok-bot" {
        let agents = collect_grok_bot_agent_options(sessions, ctx.grok_bot_account, env);
        let unbound: Vec<&NewTargetAgentOption> = agents
            .iter()
            .filter(|a| !a.has_existing_session)
            .collect();
        if let Some(ref aid) = spec.agent_id {
            match agents.iter().find(|a| a.agent_id == *aid) {
                None => {
                    unavailable_reason = Some("所选 Grok Bot Agent 在当前账号下不可用".into());
                }
                Some(agent) if agent.has_existing_session => {
                    unavailable_reason = Some(
                        "该 Grok Bot Agent 已有对应会话，请切到「选择已有会话」直接转移".into(),
                    );
                }
                Some(agent) => {
                    if spec.agent_name.is_none() {
                        spec.agent_name = Some(agent.name.clone());
                    }
                }
            }
        } else if let Some(first) = unbound.first() {
            spec.agent_id = Some(first.agent_id.clone());
            spec.agent_name = Some(first.name.clone());
        } else if agents.is_empty() {
            unavailable_reason = Some("未检测到当前账号下可用的 Grok Bot Agent".into());
        } else {
            unavailable_reason = Some(
                "Grok Bot 无法新建远端 Agent，当前账号下 Agent 均已有会话，请切到「选择已有会话」"
                    .into(),
            );
        }
    }

    let provisional_title = if spec.engine == "grok-bot" {
        spec.agent_name
            .as_deref()
            .map(|name| format!("{name}（新会话）"))
            .unwrap_or_else(|| format!("{}（新会话）", caps.label))
    } else {
        format!("{}（新会话）", caps.label)
    };

    ValidatedCreateTarget {
        spec,
        capabilities: caps,
        delivery_format,
        delivery_note,
        rules,
        provisional_title,
        available: unavailable_reason.is_none(),
        unavailable_reason,
    }
}

/// 评估全部 7 个客户端在「自动新建目标会话」模式下的可用状态与默认配置。
pub fn evaluate_new_clients(
    ctx: &AvailabilityContext<'_>,
    sessions: &[Session],
    env: &CreateEnvironment,
    selected_workspace: Option<&str>,
) -> Vec<NewTargetClientOption> {
    let mut out = Vec::with_capacity(GROUP_ORDER.len());
    for &(group_id, group_label) in GROUP_ORDER {
        let mut variants = Vec::new();
        let mut agents = Vec::new();
        let (default_engine, default_transport, requires_workspace, auto_writes_rules, supports_model_options) =
            match group_id {
                "chatgpt" => {
                    let def_tr = if env.default_chatgpt_transport == "silent" {
                        "silent"
                    } else {
                        "desktop"
                    };
                    for (tr, label) in [("desktop", "ChatGPT 桌面版"), ("silent", "ChatGPT 静默后台")] {
                        let v = validate_create_spec(
                            ctx,
                            sessions,
                            env,
                            TargetCreateSpec {
                                engine: "chatgpt".into(),
                                workspace: selected_workspace.map(str::to_string),
                                transport: Some(tr.into()),
                                ..Default::default()
                            },
                            selected_workspace,
                        );
                        variants.push(NewTargetVariantOption {
                            id: tr.into(),
                            label: label.into(),
                            engine: "chatgpt".into(),
                            transport: Some(tr.into()),
                            available: v.available,
                            unavailable_reason: v.unavailable_reason,
                            is_default: tr == def_tr,
                        });
                    }
                    ("chatgpt".to_string(), Some(def_tr.to_string()), true, false, true)
                }
                "kiro" => {
                    let pref = env
                        .default_engines
                        .get("kiro")
                        .map(String::as_str)
                        .unwrap_or("kiro");
                    let mut chosen_def = pref.to_string();
                    for (eng, label) in [("kiro", "Kiro CLI"), ("kiro-ide", "Kiro IDE")] {
                        let v = validate_create_spec(
                            ctx,
                            sessions,
                            env,
                            TargetCreateSpec {
                                engine: eng.into(),
                                workspace: selected_workspace.map(str::to_string),
                                ..Default::default()
                            },
                            selected_workspace,
                        );
                        variants.push(NewTargetVariantOption {
                            id: eng.into(),
                            label: label.into(),
                            engine: eng.into(),
                            transport: None,
                            available: v.available,
                            unavailable_reason: v.unavailable_reason,
                            is_default: eng == pref,
                        });
                    }
                    // 若默认形态不可用而另一形态可用，自动回退到可用形态。
                    if let Some(def_v) = variants.iter().find(|v| v.is_default) {
                        if !def_v.available {
                            if let Some(alt_eng) = variants.iter().find(|v| v.available).map(|v| v.engine.clone()) {
                                chosen_def = alt_eng.clone();
                                for v in &mut variants {
                                    v.is_default = v.engine == alt_eng;
                                }
                            }
                        }
                    }
                    (chosen_def, None, true, false, true)
                }
                "cursor" => ("cursor".to_string(), None, true, true, true),
                "grok" => ("grok".to_string(), None, true, true, true),
                "grok-bot" => {
                    agents = collect_grok_bot_agent_options(sessions, ctx.grok_bot_account, env);
                    ("grok-bot".to_string(), None, false, false, false)
                }
                "claude" => ("claude".to_string(), None, true, false, true),
                "antigravity" => ("antigravity".to_string(), None, true, false, true),
                other => (other.to_string(), None, true, false, false),
            };

        let validated = validate_create_spec(
            ctx,
            sessions,
            env,
            TargetCreateSpec {
                engine: default_engine.clone(),
                workspace: selected_workspace.map(str::to_string),
                transport: default_transport.clone(),
                ..Default::default()
            },
            selected_workspace,
        );

        out.push(NewTargetClientOption {
            id: group_id.into(),
            label: group_label.into(),
            default_engine,
            default_transport,
            available: validated.available,
            account_blocked: group_id == "grok"
                && env.install_blocker("grok", "Grok CLI").is_none()
                && env.grok_login_blocker.is_some(),
            unavailable_reason: validated.unavailable_reason,
            requires_workspace,
            auto_writes_rules,
            supports_model_options,
            delivery_format: validated.delivery_format,
            delivery_note: validated.delivery_note,
            rules_path: validated.rules.path,
            variants,
            agents,
            capabilities: validated.capabilities,
        });
    }
    out
}
