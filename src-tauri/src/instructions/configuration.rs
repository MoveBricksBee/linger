//! File declarations are observations, never a claim that a running host adopted them.
use super::*;

pub(super) fn observe(out: &mut Inventory, ctx: &Context, home: Option<&Path>) {
    if ctx.engine != "claude" {
        return;
    }
    let mut files = vec![];
    if let Some(home) = home {
        files.push((home.join(".claude/settings.json"), "user"));
    }
    files.push((
        Path::new(&ctx.workspace).join(".claude/settings.json"),
        "project",
    ));
    files.push((
        Path::new(&ctx.workspace).join(".claude/settings.local.json"),
        "project_local",
    ));
    for (path, scope) in files {
        if out.stopped() {
            return;
        }
        let body = match read_text(&path) {
            Ok(body) => body,
            Err(_) if matches!(fs::metadata(&path),Err(error) if error.kind()==std::io::ErrorKind::NotFound) => {
                continue
            }
            Err(error) => {
                out.gaps
                    .insert(format!("候选配置读取失败 {}：{error}", path.display()));
                continue;
            }
        };
        let config = match serde_json::from_str::<Value>(&body) {
            Ok(Value::Object(value)) => value,
            _ => {
                out.gaps
                    .insert(format!("候选配置不是有效 JSON 对象：{}", path.display()));
                continue;
            }
        };
        if let Some(overrides) = config.get("skillOverrides").and_then(Value::as_object) {
            for row in out.resources.iter_mut().filter(|row| row.kind == "skill") {
                if let Some(value) = overrides.get(&row.name).and_then(Value::as_str) {
                    if ["on", "off", "name-only", "user-invocable-only"].contains(&value) {
                        row.configuration_observations.push(json!({"sourcePath":path.to_string_lossy(),"scope":scope,
                            "field":"skillOverrides","selector":row.name,"value":value,"adoption":"unverified",
                            "impact":"按名称匹配，同名来源可能同时受影响"}));
                    } else {
                        out.gaps
                            .insert(format!("{} 的 Skill 配置值无法识别", path.display()));
                    }
                }
            }
        }
        if let Some(patterns) = config.get("claudeMdExcludes").and_then(Value::as_array) {
            for pattern in patterns.iter().filter_map(Value::as_str) {
                if !Path::new(pattern).is_absolute() || pattern.contains(['*', '?', '[', '{']) {
                    out.gaps.insert("claudeMdExcludes 的模式声明尚未按宿主 glob 语义计算，不能据此判断规则已停用".into());
                    continue;
                }
                let Ok(target) = fs::canonicalize(pattern) else {
                    continue;
                };
                for row in out
                    .resources
                    .iter_mut()
                    .filter(|row| row.kind == "rule" && row.physical_path == target)
                {
                    row.configuration_observations.push(json!({"sourcePath":path.to_string_lossy(),"scope":scope,
                        "field":"claudeMdExcludes","selector":pattern,"value":"excluded","adoption":"unverified"}));
                }
            }
        }
    }
}

pub(super) fn kiro_resources(out: &mut Inventory, ctx: &Context, config: &Value, home: &Path) {
    let Some(resources) = config.get("resources").and_then(Value::as_array) else {
        return;
    };
    for resource in resources {
        if out.stopped() {
            return;
        }
        let Some(uri) = resource.as_str() else {
            out.gaps
                .insert("Kiro Agent 含非字符串 resource，需原生宿主解释其来源".into());
            continue;
        };
        let (kind, raw) = if let Some(raw) = uri.strip_prefix("skill://") {
            ("skill", raw)
        } else if let Some(raw) = uri.strip_prefix("file://") {
            ("rule", raw)
        } else {
            out.gaps
                .insert("Kiro Agent 存在尚未接入的 resource 协议".into());
            continue;
        };
        if raw.contains('%') || raw.contains('\0') {
            out.gaps
                .insert("Kiro resource 的编码路径尚未解析，需宿主确认".into());
            continue;
        }
        let raw = if cfg!(windows) && raw.starts_with('/') && raw.as_bytes().get(2) == Some(&b':') {
            &raw[1..]
        } else {
            raw
        };
        let target = if let Some(relative) = raw.strip_prefix("~/") {
            home.join(relative)
        } else if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            Path::new(&ctx.workspace).join(raw)
        };
        let raw_pattern = raw.strip_prefix("\\\\?\\").unwrap_or(raw);
        if kind == "skill"
            && !raw_pattern.contains(['*', '?', '[', '{'])
            && target.file_name().is_some_and(|name| name != "SKILL.md")
            && !target.is_dir()
        {
            out.gaps.insert(
                "Kiro Skill resource 未指向 SKILL.md 或技能目录，未作为技能原文读取".into(),
            );
            continue;
        }
        if kind == "rule"
            && !raw_pattern.contains(['*', '?', '[', '{'])
            && !matches!(
                target.extension().and_then(|value| value.to_str()),
                Some("md" | "mdc" | "txt")
            )
        {
            out.gaps
                .insert("Kiro Agent 的非文本/非指令 resource 未归为规则，需宿主确认其角色".into());
            continue;
        }
        let value = target.to_string_lossy();
        let offset = if value.starts_with("\\\\?\\") { 4 } else { 0 };
        if let Some(index) = value[offset..]
            .find(['*', '?', '[', '{'])
            .map(|index| index + offset)
        {
            let prefix = &value[..index];
            let folder = Path::new(prefix)
                .parent()
                .filter(|_| !prefix.ends_with(['/', '\\']))
                .unwrap_or(Path::new(prefix));
            if folder.as_os_str().is_empty() {
                out.gaps.insert("Kiro resource glob 缺少明确目录".into());
                continue;
            }
            out.directory(ctx, folder, kind, "agent_resource");
            out.gaps
                .insert("Kiro glob resource 仅枚举候选目录，匹配与加载仍需宿主确认".into());
        } else if target.is_dir() {
            out.directory(ctx, &target, kind, "agent_resource");
        } else {
            let present = target.is_file();
            out.add(ctx, &target, kind, "agent_resource", vec![]);
            if !present {
                out.gaps
                    .insert(format!("Kiro resource 来源不可用：{}", target.display()));
            }
        }
    }
}
