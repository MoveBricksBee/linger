//! Session-bound instruction inventory. Discovery and host adoption are separate facts.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

mod configuration;
mod controls;
mod scans;

use crate::store::{Session, Store};

const MAX_BYTES: u64 = 256 * 1024;
const MAX_ENTRIES: usize = 4000;
const MAX_RESOURCES: usize = 500;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub context_id: String,
    pub host_id: String,
    pub session_id: String,
    pub engine: String,
    pub transport: String,
    pub workspace: String,
    pub binding_status: String,
    pub configuration_target_id: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Resource {
    resource_id: String,
    kind: String,
    name: String,
    description: String,
    source_kind: String,
    path: String,
    aliases: Vec<String>,
    import_chain: Vec<String>,
    content_revision: String,
    configured_mode: String,
    conditions: Value,
    applicability: String,
    observed_loaded: String,
    controllable: bool,
    reason: String,
    integration_role: bool,
    configuration_observations: Vec<Value>,
    #[serde(skip)]
    physical_path: PathBuf,
    #[serde(skip)]
    inline_text: Option<String>,
    #[serde(skip)]
    inline_origin: Option<PathBuf>,
}

struct Inventory {
    resources: Vec<Resource>,
    gaps: BTreeSet<String>,
    seen: BTreeSet<(String, PathBuf)>,
    entries: usize,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    timed_out: bool,
    sources: Vec<Value>,
    source_errors: Vec<(String, String)>,
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn host_id(dir: &Path) -> Result<String, String> {
    let path = dir.join("instruction-host-id");
    if let Ok(value) = fs::read_to_string(&path) {
        if !value.trim().is_empty() {
            return Ok(value.trim().into());
        }
        return Err("执行主机标识损坏，请保留原件并核对应用数据目录".into());
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            let id = crate::store::gen_id("instructions-host");
            file.write_all(id.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
            Ok(id)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let id = fs::read_to_string(path).map_err(|e| e.to_string())?;
            if id.trim().is_empty() {
                return Err("执行主机标识正在初始化，请重试".into());
            }
            Ok(id.trim().into())
        }
        Err(e) => Err(e.to_string()),
    }
}

fn engine(session: &Session) -> String {
    if let Some(name) = session.extra.get("platform").and_then(Value::as_str) {
        if [
            "cursor",
            "claude",
            "kiro",
            "grok",
            "grok-bot",
            "chatgpt",
            "antigravity",
        ]
        .contains(&name)
        {
            return name.into();
        }
        return "unknown".into();
    }
    for (prefix, engine) in [
        ("grokbot-", "grok-bot"),
        ("grok-", "grok"),
        ("claude-", "claude"),
        ("kiro-", "kiro"),
        ("chatgpt-", "chatgpt"),
        ("antigravity-", "antigravity"),
    ] {
        if session.id.starts_with(prefix) {
            return engine.into();
        }
    }
    if crate::cursor_identity::looks_like_composer_id(&session.id) {
        "cursor"
    } else {
        "unknown"
    }
    .into()
}

fn context(store: &Store, session_id: &str) -> Result<Context, String> {
    let (engine, authoritative, raw_workspace, transport, identity) = store
        .read(|data| {
            let s = data.sessions.sessions.iter().find(|s| s.id == session_id)?;
            let engine = engine(s);
            let transport = if engine == "chatgpt" {
                s.extra
                    .get("chatgptTransport")
                    .and_then(Value::as_str)
                    .unwrap_or("desktop")
            } else {
                "native"
            }
            .to_string();
            let identity = json!({"source":s.workspace_source,"client":s.extra.get("clientId"),
            "thread":s.extra.get("threadId"),"agent":s.extra.get("botAgentId"),
            "owner":s.extra.get("chatgptNativeThreadId"),"ownerJob":s.extra.get("chatgptNativeOwnedJobName"),
            "ownerBoot":s.extra.get("chatgptNativeSharedWriterBoot"),"account":s.extra.get("botAccountId"),
            "autonomyAccount":s.extra.get("chatgptAutonomyAccountId")});
            Some((
                engine,
                s.workspace_is_authoritative(),
                s.workspace.clone(),
                transport,
                identity,
            ))
        })
        .ok_or("会话不存在，请重新打开管理面板")?;
    let workspace = raw_workspace
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| fs::canonicalize(s).ok())
        .filter(|p| p.is_dir());
    let binding = if workspace.is_some() && authoritative {
        "authoritative"
    } else {
        "unavailable"
    };
    let workspace = workspace
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let host = host_id(store.dir())?;
    // Configuration ownership is shared by project/account/agent; a chat or window is not a configuration domain.
    let workspace_key = if cfg!(windows) {
        workspace.to_lowercase()
    } else {
        workspace.clone()
    };
    let target = digest(
        json!([
            host,
            engine,
            transport,
            workspace_key,
            identity.get("agent"),
            identity.get("account"),
            identity.get("autonomyAccount")
        ])
        .to_string()
        .as_bytes(),
    );
    Ok(Context {
        context_id: digest(
            json!([target, session_id, binding, identity])
                .to_string()
                .as_bytes(),
        ),
        host_id: host,
        session_id: session_id.into(),
        engine,
        transport,
        workspace,
        binding_status: binding.into(),
        configuration_target_id: target,
    })
}

fn read_text(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("来源不是普通文件".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("文件超过 256 KiB 预览预算".into());
    }
    String::from_utf8(bytes).map_err(|_| "来源不是 UTF-8 文本".into())
}

pub(crate) fn metadata(body: &str, key: &str) -> String {
    if key == "description" {
        return crate::commands::workspace::skill_description(body)
            .chars()
            .take(600)
            .collect();
    }
    if body.lines().next().map(str::trim) != Some("---") {
        return String::new();
    }
    let mut found = false;
    let mut result = Vec::new();
    for line in body.lines().skip(1).take_while(|line| line.trim() != "---") {
        if found {
            if line.starts_with([' ', '\t']) {
                result.push(line.trim().to_string());
                continue;
            }
            break;
        }
        if let Some(value) = line.strip_prefix(&format!("{key}:")) {
            let value = value.trim().trim_matches(['\'', '"']);
            if value.is_empty() || ["|", "|-", ">", ">-"].contains(&value) {
                found = true;
            } else {
                return value.chars().take(600).collect();
            }
        }
    }
    result.join(" ").chars().take(600).collect()
}

impl Inventory {
    fn new() -> Self {
        Self {
            resources: vec![],
            gaps: BTreeSet::new(),
            seen: BTreeSet::new(),
            entries: 0,
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(5),
            timed_out: false,
            sources: vec![],
            source_errors: vec![],
        }
    }

    fn gap(&mut self, kind: &str, message: String) {
        self.gaps.insert(message.clone());
        self.source_errors.push((kind.into(), message));
    }

    fn kind_gaps(&self, kind: &str) -> BTreeSet<String> {
        let typed = self
            .source_errors
            .iter()
            .map(|(_, message)| message.clone())
            .collect::<BTreeSet<_>>();
        self.gaps
            .difference(&typed)
            .cloned()
            .chain(
                self.source_errors
                    .iter()
                    .filter(|(entry, _)| entry == kind)
                    .map(|(_, message)| message.clone()),
            )
            .collect()
    }

    fn stopped(&mut self) -> bool {
        if self.cancelled.load(Ordering::Relaxed) {
            return true;
        }
        if Instant::now() >= self.deadline {
            self.timed_out = true;
            self.gaps
                .insert("目录扫描达到时间预算，部分来源尚未枚举，可刷新重试".into());
            return true;
        }
        false
    }

    fn add(&mut self, ctx: &Context, path: &Path, kind: &str, source: &str, chain: Vec<String>) {
        if self.stopped() {
            return;
        }
        if self.resources.len() >= MAX_RESOURCES {
            self.gaps.insert("资源达到 500 条扫描预算".into());
            return;
        }
        let physical = match fs::canonicalize(path) {
            Ok(path) => path,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                self.gap(kind, format!("{}：{e}", path.display()));
                return;
            }
        };
        let key = (kind.into(), physical.clone());
        let logical = path.to_string_lossy().into_owned();
        if !self.seen.insert(key) {
            if let Some(row) = self
                .resources
                .iter_mut()
                .find(|r| r.kind == kind && r.physical_path == physical)
            {
                if !row.aliases.contains(&logical) {
                    row.aliases.push(logical);
                }
                for parent in chain {
                    if !row.import_chain.contains(&parent) {
                        row.import_chain.push(parent);
                    }
                }
            }
            return;
        }
        let content = read_text(&physical);
        let body = content.as_deref().unwrap_or("");
        let filename = if kind == "skill" {
            path.parent().and_then(Path::file_name)
        } else {
            path.file_name()
        };
        let original = filename
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = metadata(body, "name");
        let mode = if kind == "skill" {
            if metadata(body, "disable-model-invocation") == "true" {
                "manual"
            } else {
                "unknown"
            }
        } else if metadata(body, "alwaysApply") == "true" {
            "always"
        } else if !metadata(body, "globs").is_empty() || !metadata(body, "paths").is_empty() {
            "conditional"
        } else {
            "unknown"
        };
        let integration = body.contains("<!-- linger-wait -->")
            || body.contains("# Linger MCP Usage Directive")
            || original.to_lowercase().starts_with("linger.");
        let reason = match &content {
            Ok(_) => "当前宿主版本的项目级启停尚未认证".into(),
            Err(error) => {
                self.gap(kind, format!("{logical}：{error}"));
                format!("原文读取失败：{error}")
            }
        };
        let mut next_chain = chain.clone();
        next_chain.push(logical.clone());
        self.resources.push(Resource {
            resource_id: digest(
                json!([ctx.configuration_target_id, kind, physical])
                    .to_string()
                    .as_bytes(),
            ),
            kind: kind.into(),
            name: if name.is_empty() { original } else { name },
            description: metadata(body, "description"),
            source_kind: source.into(),
            path: logical.clone(),
            aliases: vec![logical.clone()],
            import_chain: chain,
            content_revision: match &content {
                Ok(body)=>digest(body.as_bytes()),
                Err(error)=>format!("unavailable-{}",digest(json!([physical,error]).to_string().as_bytes())),
            },
            configured_mode: mode.into(),
            conditions: json!({"paths":metadata(body,"paths"),"globs":metadata(body,"globs"),"alwaysApply":metadata(body,"alwaysApply")}),
            applicability: "unknown".into(),
            observed_loaded: "unknown".into(),
            controllable: false,
            reason,
            integration_role: integration,
            configuration_observations: vec![],
            physical_path: physical,
            inline_text: None,
            inline_origin: None,
        });
        // Only standalone @path imports are recognized here. Embedded references remain a coverage gap.
        if kind == "rule" && ctx.engine == "claude" {
            if next_chain.len() >= 16 {
                self.gaps.insert(format!("导入链达到 16 层预算：{logical}"));
                return;
            }
            for line in body.lines().filter_map(|s| s.trim().strip_prefix('@')) {
                let import = line.trim().trim_matches(['\'', '"']);
                if import.is_empty() || import.contains(' ') || import.contains('`') {
                    continue;
                }
                if !["md", "mdc"].contains(
                    &Path::new(import)
                        .extension()
                        .and_then(|s| s.to_str())
                        .unwrap_or(""),
                ) {
                    continue;
                }
                let imported = path.parent().unwrap_or(Path::new("")).join(import);
                if !imported.is_file() {
                    self.gap("rule", format!("导入来源不可用：{}", imported.display()));
                }
                self.add(ctx, &imported, "rule", "import", next_chain.clone());
            }
        }
    }

    fn directory(&mut self, ctx: &Context, root: &Path, kind: &str, source: &str) {
        if self.stopped() {
            return;
        }
        let before = self.resources.len();
        let errors_start = self.source_errors.len();
        let missing =
            matches!(fs::metadata(root),Err(error) if error.kind()==std::io::ErrorKind::NotFound);
        self.directory_scan(ctx, root, kind, source);
        let errors = self.source_errors[errors_start..]
            .iter()
            .map(|(_, message)| message.clone())
            .collect::<BTreeSet<_>>();
        self.sources.push(
            json!({"kind":kind,"sourceKind":source,"path":root.to_string_lossy(),
            "status":if !errors.is_empty() && self.resources.len()==before {"unavailable"}
                else if errors.is_empty() && !self.timed_out && self.resources.len()<MAX_RESOURCES && self.entries<MAX_ENTRIES {"complete"} else {"partial"},
            "present":!missing,"resources":self.resources.len()-before,"errors":errors}),
        );
    }

    fn directory_scan(&mut self, ctx: &Context, root: &Path, kind: &str, source: &str) {
        let mut pending = vec![(root.to_path_buf(), 0usize)];
        let mut directories = BTreeSet::new();
        while let Some((dir, depth)) = pending.pop() {
            if self.stopped() {
                return;
            }
            if self.entries >= MAX_ENTRIES {
                self.gaps.insert("目录达到 4000 项扫描预算".into());
                return;
            }
            let canonical = match fs::canonicalize(&dir) {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    self.gap(kind, format!("{}：{e}", dir.display()));
                    continue;
                }
            };
            if !directories.insert(canonical) {
                continue;
            }
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) => {
                    self.gap(kind, format!("{}：{e}", dir.display()));
                    continue;
                }
            };
            for entry in entries {
                if self.stopped() {
                    return;
                }
                self.entries += 1;
                if self.entries > MAX_ENTRIES {
                    self.gaps.insert("目录达到 4000 项扫描预算".into());
                    return;
                }
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        self.gap(kind, e.to_string());
                        continue;
                    }
                };
                let path = entry.path();
                if path.is_dir() {
                    if depth < 8 {
                        pending.push((path, depth + 1));
                    } else {
                        self.gap(kind, format!("目录超过 8 层：{}", path.display()));
                    }
                } else if (kind == "skill" && entry.file_name() == "SKILL.md")
                    || (kind == "rule"
                        && matches!(
                            path.extension().and_then(|e| e.to_str()),
                            Some("md" | "mdc")
                        ))
                {
                    self.add(ctx, &path, kind, source, vec![]);
                }
            }
        }
    }

    fn inline(
        &mut self,
        ctx: &Context,
        name: &str,
        source: &str,
        body: String,
        origin: Option<PathBuf>,
    ) {
        self.resources.push(Resource {
            resource_id: digest(json!([ctx.context_id, name, source]).to_string().as_bytes()),
            kind: "rule".into(),
            name: name.into(),
            description: String::new(),
            source_kind: "linger".into(),
            path: source.into(),
            aliases: vec![],
            import_chain: vec![],
            content_revision: digest(body.as_bytes()),
            configured_mode: "host_managed".into(),
            conditions: json!({}),
            applicability: "unknown".into(),
            observed_loaded: "unknown".into(),
            controllable: false,
            reason: "由 Linger 接管配置提供，加载及停用需宿主认证".into(),
            integration_role: true,
            configuration_observations: vec![],
            physical_path: PathBuf::new(),
            inline_text: Some(body),
            inline_origin: origin,
        });
    }

    fn nested(
        &mut self,
        ctx: &Context,
        root: &Path,
        files: &[&str],
        skills: &[&str],
        rules: &[&str],
    ) {
        let mut pending = vec![(root.to_path_buf(), 0)];
        while let Some((dir, depth)) = pending.pop() {
            if self.stopped() {
                return;
            }
            if depth >= 8 || self.entries >= MAX_ENTRIES {
                self.gaps
                    .insert("嵌套来源达到扫描预算，部分子目录尚未枚举".into());
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                self.gaps
                    .insert(format!("无法枚举嵌套目录：{}", dir.display()));
                continue;
            };
            for entry in entries {
                if self.stopped() {
                    return;
                }
                self.entries += 1;
                if self.entries >= MAX_ENTRIES {
                    self.gaps.insert("嵌套来源达到扫描预算，部分子目录尚未枚举".into());
                    return;
                }
                let Ok(entry) = entry else {
                    self.gaps.insert("部分嵌套来源读取失败".into());
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !kind.is_dir()
                    || name.starts_with('.')
                    || ["node_modules", "target", "build", "dist", "vendor"]
                        .contains(&name.as_ref())
                {
                    continue;
                }
                let path = entry.path();
                for file in files {
                    self.add(ctx, &path.join(file), "rule", "nested", vec![]);
                }
                for skill in skills {
                    self.directory(ctx, &path.join(skill), "skill", "nested");
                }
                for rule in rules {
                    self.directory(ctx, &path.join(rule), "rule", "nested");
                }
                pending.push((path, depth + 1));
            }
        }
    }
}

#[cfg(test)]
fn inventory(ctx: &Context, home: Option<&Path>) -> Inventory {
    inventory_cancellable(ctx, home, Arc::new(AtomicBool::new(false)))
}

fn inventory_cancellable(
    ctx: &Context,
    home: Option<&Path>,
    cancelled: Arc<AtomicBool>,
) -> Inventory {
    let mut out = Inventory::new();
    out.cancelled = cancelled;
    out.gaps
        .insert("宿主尚未提供本会话的完整加载证据".into());
    out.gaps
        .insert("插件、团队/托管、云端和内置来源尚未完整接入".into());
    if ctx.binding_status != "authoritative" {
        out.gaps
            .insert("项目归属尚未确认，请等待宿主绑定后刷新".into());
        return out;
    }
    let root = Path::new(&ctx.workspace);
    let (skill_roots, rule_roots, instruction_files): (&[&str], &[&str], &[&str]) =
        match ctx.engine.as_str() {
            "cursor" => (
                &[
                    ".cursor/skills",
                    ".agents/skills",
                    ".claude/skills",
                    ".codex/skills",
                ],
                &[".cursor/rules"],
                &["AGENTS.md", ".cursorrules"],
            ),
            "claude" => (
                &[".claude/skills"],
                &[".claude/rules"],
                &[
                    "CLAUDE.md",
                    "CLAUDE.local.md",
                    ".claude/CLAUDE.md",
                    "AGENTS.md",
                ],
            ),
            "chatgpt" => (
                &[".agents/skills", ".codex/skills"],
                &[],
                &["AGENTS.md", "AGENTS.override.md"],
            ),
            "antigravity" => (
                &[".agent/skills"],
                &[".agent/rules", ".agents/rules"],
                &["AGENTS.md", "GEMINI.md"],
            ),
            "grok" => (
                &[
                    ".grok/skills",
                    ".agents/skills",
                    ".claude/skills",
                    ".cursor/skills",
                ],
                &[".grok/rules", ".claude/rules", ".cursor/rules"],
                &[
                    "AGENTS.md",
                    "Agents.md",
                    "AGENT.md",
                    "GROK.md",
                    "CLAUDE.md",
                    "CLAUDE.local.md",
                ],
            ),
            "kiro" => (&[], &[], &[]),
            _ => {
                out.gaps.insert("当前客户端未提供可靠的本地资源目录".into());
                return out;
            }
        };
    for path in skill_roots {
        out.directory(ctx, &root.join(path), "skill", "project");
    }
    for path in rule_roots {
        out.directory(ctx, &root.join(path), "rule", "project");
    }
    for path in instruction_files {
        out.add(ctx, &root.join(path), "rule", "project", vec![]);
    }
    if let Some(home) = home {
        match ctx.engine.as_str() {
            "cursor" => {
                for root in [
                    ".cursor/skills",
                    ".agents/skills",
                    ".claude/skills",
                    ".codex/skills",
                ] {
                    out.directory(ctx, &home.join(root), "skill", "user");
                }
            }
            "claude" => {
                out.directory(ctx, &home.join(".claude/skills"), "skill", "user");
                out.directory(ctx, &home.join(".claude/rules"), "rule", "user");
                out.add(ctx, &home.join(".claude/CLAUDE.md"), "rule", "user", vec![]);
            }
            "chatgpt" => {
                out.directory(ctx, &home.join(".agents/skills"), "skill", "user");
                out.directory(ctx, &home.join(".codex/skills"), "skill", "user");
                out.add(ctx, &home.join(".codex/AGENTS.md"), "rule", "user", vec![]);
            }
            "grok" => {
                out.directory(ctx, &home.join(".grok/rules"), "rule", "user");
                for directory in [
                    ".grok/skills",
                    ".agents/skills",
                    ".claude/skills",
                    ".cursor/skills",
                ] {
                    out.directory(ctx, &home.join(directory), "skill", "user");
                }
                out.directory(ctx, &home.join(".claude/rules"), "rule", "user");
                out.add(ctx, &home.join(".claude/CLAUDE.md"), "rule", "user", vec![]);
            }
            "antigravity" => {
                out.directory(
                    ctx,
                    &home.join(".gemini/antigravity/skills"),
                    "skill",
                    "user",
                );
                out.add(ctx, &home.join(".gemini/GEMINI.md"), "rule", "user", vec![]);
                out.add(
                    ctx,
                    &home.join(".gemini/rules/linger.md"),
                    "rule",
                    "linger",
                    vec![],
                );
                out.directory(
                    ctx,
                    &home.join(".gemini/config/plugins/linger/rules"),
                    "rule",
                    "plugin",
                );
                out.add(
                    ctx,
                    &home.join(".gemini/antigravity/mcp/linger/instructions.md"),
                    "rule",
                    "linger",
                    vec![],
                );
            }
            "kiro" => {
                let local = root.join(".kiro/agents/linger-acp.json");
                let path = if !matches!(fs::metadata(&local),Err(error) if error.kind()==std::io::ErrorKind::NotFound)
                {
                    local
                } else {
                    home.join(".kiro/agents/linger-acp.json")
                };
                match read_text(&path).and_then(|body| {
                    serde_json::from_str::<Value>(&body).map_err(|e| e.to_string())
                }) {
                    Ok(config) => {
                        if let Some(prompt) = config.get("prompt").and_then(Value::as_str) {
                            out.inline(
                                ctx,
                                "Linger ACP Agent 指令",
                                &format!("{} · prompt", path.display()),
                                prompt.into(),
                                Some(path.clone()),
                            );
                        }
                        configuration::kiro_resources(&mut out, ctx, &config, home);
                        out.gaps.insert(
                            "Kiro 当前 Agent 的 resources 与额外 steering 来源需宿主确认".into(),
                        );
                    }
                    Err(error) => {
                        out.gaps.insert(format!("Kiro Agent 指令不可用：{error}"));
                    }
                }
            }
            _ => {}
        }
    }
    for parent in root.ancestors().skip(1).take(32) {
        for file in instruction_files {
            out.add(ctx, &parent.join(file), "rule", "ancestor", vec![]);
        }
        if matches!(ctx.engine.as_str(), "chatgpt" | "cursor" | "grok") {
            for directory in skill_roots {
                out.directory(ctx, &parent.join(directory), "skill", "ancestor");
            }
        }
    }
    // The optional recursive scan shares the budget with direct sources.
    if ctx.engine != "kiro" {
        out.nested(ctx, root, instruction_files, skill_roots, rule_roots);
    }
    configuration::observe(&mut out, ctx, home);
    if ctx.engine == "chatgpt" && ctx.transport == "silent" {
        out.inline(
            ctx,
            "Linger 静默通道指令",
            "原生 thread 创建/恢复 · developerInstructions",
            crate::platforms::chatgpt_native::wait_instructions(&ctx.session_id),
            None,
        );
    }
    out.gaps
        .insert("嵌套工作目录、附加目录、复杂导入及原生注入仍需对应宿主确认".into());
    out.resources.sort_by(|a, b| {
        (&a.kind, &a.source_kind, &a.path).cmp(&(&b.kind, &b.source_kind, &b.path))
    });
    out
}

pub fn request(store: &Store, body: &Value) -> Result<Value, String> {
    let ctx = context(store, text(body, "sessionId"))?;
    let action = text(body, "action");
    if !matches!(action, "list" | "cancel") && text(body, "contextId") != ctx.context_id {
        return Err("会话或项目绑定已变化，请刷新管理面板".into());
    }
    if action == "cancel" {
        return scans::cancel(store, &ctx, text(body, "requestId"));
    }
    let bound = ctx.binding_status == "authoritative";
    if action != "list" && !bound {
        return Err("项目归属尚未确认，请等待宿主绑定后刷新".into());
    }
    if action == "toggle" {
        return controls::apply(store, &ctx, body);
    }
    let observe_host = bound && ctx.engine == "chatgpt" && ctx.transport == "silent";
    if action == "observe_host" {
        if !observe_host {
            return Err("此会话通道未提供可核对的宿主技能目录".into());
        }
        let snapshot = scans::snapshot(store, &ctx, text(body, "inventoryRevision"))?;
        let native = crate::platforms::chatgpt_native::inspect_session_skills(
            store, &ctx.session_id, &ctx.workspace,
        )?;
        if context(store, &ctx.session_id)?.context_id != ctx.context_id {
            return Err("核对期间项目绑定已变化，请刷新管理面板".into());
        }
        return host_skill_evidence(&ctx, &snapshot, &native);
    }
    if !matches!(action, "list" | "content") {
        return Err(if matches!(action, "apply" | "reset") {
            "当前目标的原生项目级启停尚未通过认证，配置保持只读"
        } else {
            "未知的资源管理操作"
        }
        .into());
    }
    if action == "content" && !text(body, "inventoryRevision").is_empty() {
        let rows = scans::snapshot(store, &ctx, text(body, "inventoryRevision"))?;
        let row = rows
            .iter()
            .find(|row| row.resource_id == text(body, "resourceId"))
            .ok_or("资源不属于当前目录快照，请刷新")?;
        // Imported files and Agent resources depend on another document's current declarations.
        // Refresh their authority graph instead of retaining a removed import/resource for the cache TTL.
        if row.import_chain.is_empty()
            && row.source_kind != "agent_resource"
            && row.inline_origin.is_none()
        {
            let result = content_response(&ctx, &rows, body)?;
            if context(store, &ctx.session_id)?.context_id != ctx.context_id {
                return Err("读取期间项目绑定已变化，请刷新".into());
            }
            return Ok(result);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let lease = scans::begin(store, &ctx, text(body, "requestId"))?;
    let mut out = inventory_cancellable(&ctx, home.as_deref(), lease.flag.clone());
    if bound {
        controls::augment(store, &ctx, &mut out)?;
    }
    if lease.flag.load(Ordering::Relaxed) {
        return Err("目录扫描已取消".into());
    }
    if context(store, &ctx.session_id)?.context_id != ctx.context_id {
        return Err("扫描期间项目绑定已变化，请刷新管理面板".into());
    }
    match action {
        "list" => {
            let available = bound && !matches!(ctx.engine.as_str(), "unknown" | "grok-bot");
            let skill_capability = if available
                && (ctx.engine != "kiro" || out.resources.iter().any(|row| row.kind == "skill"))
            {
                "read_only"
            } else {
                "unavailable"
            };
            let rule_capability = if available {
                "read_only"
            } else {
                "unavailable"
            };
            let revision = digest(
                serde_json::to_string(&out.resources)
                    .map_err(|e| e.to_string())?
                    .as_bytes(),
            );
            scans::remember(store, &ctx, &revision, &out.resources);
            let by_kind = json!({"skill":{"gaps":out.kind_gaps("skill")},"rule":{"gaps":out.kind_gaps("rule")}});
            Ok(
                json!({"ok":true,"context":ctx,"revision":revision,"resources":out.resources,
                "coverage":{"skill":if skill_capability=="unavailable" {"unavailable"} else {"partial"},
                "rule":if rule_capability=="unavailable" {"unavailable"} else {"partial"},"sources":out.sources,"byKind":by_kind,"gaps":out.gaps},
                "capabilities":{"skill":skill_capability,"rule":rule_capability,"observeHost":observe_host},"checkedAt":crate::store::now_ms()}),
            )
        }
        "content" => {
            let result = content_response(&ctx, &out.resources, body)?;
            if context(store, &ctx.session_id)?.context_id != ctx.context_id {
                return Err("读取期间项目绑定已变化，请刷新".into());
            }
            Ok(result)
        }
        _ => unreachable!(),
    }
}

fn host_skill_evidence(ctx: &Context, resources: &[Resource], native: &Value) -> Result<Value, String> {
    let entries = native["data"].as_array().ok_or("宿主未返回技能目录")?;
    let entry = entries.iter().find(|entry| {
        entry["cwd"].as_str().and_then(|cwd| Path::new(cwd).canonicalize().ok()).as_deref()
            == Some(Path::new(&ctx.workspace))
    }).ok_or("宿主返回的技能目录与当前项目不一致")?;
    let skills = entry["skills"].as_array().ok_or("宿主未返回技能目录")?;
    let mut complete = entry["errors"].is_null()
        || entry["errors"].as_array().is_some_and(Vec::is_empty);
    let key = |path: &Path| {
        let path = crate::commands::normalize_path(path);
        if cfg!(windows) { path.to_lowercase() } else { path }
    };
    let mut catalog = HashMap::new();
    for skill in skills {
        let Some(path) = skill["path"].as_str().map(Path::new).filter(|path| path.is_absolute()) else {
            complete = false;
            continue;
        };
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        catalog.insert(key(&canonical), skill["enabled"].as_bool());
    }
    let rows = resources.iter().filter(|row| row.kind == "skill").map(|row| {
        let path = if row.configured_mode == "disabled" { Path::new(&row.path) } else { &row.physical_path };
        let state = match catalog.get(&key(path)) {
            Some(Some(true)) => "native_catalog_enabled",
            Some(Some(false)) => "native_catalog_disabled",
            Some(None) => "native_catalog_listed",
            None if complete => "native_catalog_absent",
            None => "native_catalog_unverified",
        };
        json!({"resourceId":row.resource_id,"state":state})
    }).collect::<Vec<_>>();
    Ok(json!({"ok":true,"contextId":ctx.context_id,"rows":rows,"complete":complete,
        "source":"native skills/list forceReload","checkedAt":crate::store::now_ms(),
        "semanticUseProven":false,"errors":entry["errors"]}))
}

fn content_response(ctx: &Context, resources: &[Resource], body: &Value) -> Result<Value, String> {
    let row = resources
        .iter()
        .find(|r| r.resource_id == text(body, "resourceId"))
        .ok_or("来源已变化或资源不属于当前项目，请刷新")?;
    if row.content_revision != text(body, "contentRevision") {
        return Err("来源内容已变化，请刷新后查看当前版本".into());
    }
    if row.content_revision.starts_with("unavailable-") {
        return Err("目录读取时原文不可用，请刷新后重试".into());
    }
    let body = match &row.inline_text {
        Some(body) => match &row.inline_origin {
            Some(origin) => serde_json::from_str::<Value>(&read_text(origin)?)
                .map_err(|_| "Agent 配置已变化，请刷新")?
                .get("prompt")
                .and_then(Value::as_str)
                .ok_or("Agent prompt 已变化，请刷新")?
                .to_string(),
            None => body.clone(),
        },
        None if row.configured_mode == "disabled" => {
            let original = Path::new(&row.path);
            if !controls::missing(original) || !controls::regular(&row.physical_path)
                || row.physical_path.canonicalize().ok().as_ref() != Some(&row.physical_path)
            {
                return Err("来源文件或备份已变化，请刷新后查看".into());
            }
            let body = read_text(&row.physical_path)?;
            if !controls::missing(original) {
                return Err("来源文件已变化，请刷新后查看".into());
            }
            body
        }
        None => {
            if fs::canonicalize(&row.physical_path).map_err(|e| e.to_string())? != row.physical_path
                || fs::canonicalize(&row.path).map_err(|e| e.to_string())? != row.physical_path
            {
                return Err("来源链接已变化，请刷新后查看".into());
            }
            read_text(&row.physical_path)?
        }
    };
    if digest(body.as_bytes()) != row.content_revision {
        return Err("读取期间来源已变化，请刷新后重试".into());
    }
    Ok(
        json!({"ok":true,"contextId":ctx.context_id,"resourceId":row.resource_id,"contentRevision":row.content_revision,"text":body}),
    )
}

#[tauri::command]
pub async fn instruction_request(
    window: tauri::WebviewWindow,
    request: Value,
) -> Result<Value, String> {
    if window.label() != crate::MAIN_WINDOW_LABEL {
        return Err("无权访问资源管理".into());
    }
    use tauri::Manager;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || self::request(&app.state::<Store>(), &request))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests;
