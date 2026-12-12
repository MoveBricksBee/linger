use super::types::*;

pub struct TargetPromptInput<'a> {
    pub mode: HandoffMode,
    pub source_label: &'a str,
    pub source_title: &'a str,
    pub source_workspace: Option<&'a str>,
    pub target_caps: &'a ClientCapabilities,
    pub rules_path: Option<&'a str>,
    pub delivery_format: DeliveryFormat,
    pub context_path: Option<&'a str>,
    pub inline_content: Option<&'a str>,
}

pub struct BuiltTargetPrompts {
    pub chunks: Vec<String>,
    pub total_inline_chars: Option<usize>,
    pub recommend_summary: bool,
}

fn mode_descriptors(mode: HandoffMode, source_label: &str) -> (&'static str, String, &'static str) {
    match mode {
        HandoffMode::NativeArchive => (
            "LINGER HANDOFF — READ ARCHIVED CONTEXT",
            format!("Cleaned {source_label} conversation archive"),
            "role-by-role history, assistant process, tool activity summaries, project constraints, decisions, blockers, and current state",
        ),
        HandoffMode::ContextFile => (
            "LINGER HANDOFF — READ EXPORTED CHAT",
            format!("Full Linger conversation export ({source_label})"),
            "prior user messages, assistant replies, decisions, constraints, file paths, risks, and open work",
        ),
        HandoffMode::ContextFileSummarize => (
            "LINGER HANDOFF — READ SUMMARY",
            format!("Structured handoff summary ({source_label})"),
            "background, goals, key decisions, technical notes, constraints, risks, and follow-up items",
        ),
    }
}

fn reply_instruction(caps: &ClientCapabilities, rules_path: Option<&str>) -> &'static str {
    match caps.reply_channel {
        ReplyChannel::McpWait => {
            "Please send visible replies through the Linger MCP `wait_for_user_input` tool."
        }
        ReplyChannel::NativeOrMcp if rules_path.is_some() => {
            "Follow the workspace Linger rules for replies (or reply directly in this conversation if Linger MCP wait is not active)."
        }
        ReplyChannel::NativeOrMcp | ReplyChannel::Native => {
            "Reply directly in this conversation."
        }
    }
}

/// 按字符边界和换行切分长正文，保证每段 UTF-8 合法且不超过 `max_chars`。
pub fn split_inline_chunks(content: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(1_024);
    let total_chars = content.chars().count();
    if total_chars <= limit {
        return vec![content.to_string()];
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let bytes = content.as_bytes();
    while start < bytes.len() {
        let rest = &content[start..];
        if rest.chars().count() <= limit {
            chunks.push(rest.to_string());
            break;
        }
        let mut end = 0usize;
        let mut count = 0usize;
        let mut last_newline = None;
        for (idx, ch) in rest.char_indices() {
            if count >= limit {
                end = idx;
                break;
            }
            if ch == '\n' && count >= limit / 2 {
                last_newline = Some(idx + 1);
            }
            count += 1;
            end = idx + ch.len_utf8();
        }
        let split_at = last_newline.unwrap_or(end).max(1);
        chunks.push(rest[..split_at].to_string());
        start += split_at;
    }
    chunks
}

/// 生成目标会话实际收到的提示词（`preview` 与 `start` 必须共用此函数）。
pub fn build_target_prompts(input: TargetPromptInput<'_>) -> BuiltTargetPrompts {
    let (title, context_type, context_scope) = mode_descriptors(input.mode, input.source_label);
    let rules_path = input.rules_path.map(str::trim).filter(|s| !s.is_empty());
    let source_ws_line = input
        .source_workspace
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|ws| format!("\nSource workspace:\n{ws}"))
        .unwrap_or_default();

    let rules_lead = if rules_path.is_some() {
        "Please first read the Linger rules file for this client/workspace to understand how replies should be handled in this session. Then review the transferred context below to understand the previous conversation's background, progress, key decisions, related files, and pending items."
    } else {
        "Please review the transferred context below to understand the previous conversation's background, progress, key decisions, related files, and pending items."
    };

    let rules_section = match rules_path {
        Some(path) => format!("\n\nLinger rules file:\n{path}"),
        None => String::new(),
    };

    let reply_hint = reply_instruction(input.target_caps, rules_path);
    let source_meta = format!(
        "Source client: {} ({})\nTarget client: {} ({}){}",
        input.source_label,
        input.source_title,
        input.target_caps.label,
        input.target_caps.engine,
        source_ws_line
    );

    if input.delivery_format == DeliveryFormat::FileRef {
        let context_path = input
            .context_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("（确认转移后将替换为交接文件的绝对路径）");
        let prompt = format!(
            "[{title}]\n\nThis session is now connected to the previous conversation context.\n\n{rules_lead}\n\n{source_meta}{rules_section}\n\nTransferred context file:\n{context_path}\n\nContext type:\n{context_type}\n\nContext covers:\n{context_scope}\n\nContinue collaborating based on this context. The context file is only historical reference. If anything is unclear or missing, ask the user for confirmation. {reply_hint}"
        );
        return BuiltTargetPrompts {
            chunks: vec![prompt],
            total_inline_chars: None,
            recommend_summary: false,
        };
    }

    // Inline 投递：正文直接嵌入消息中，单条上限 80,000 字符；超过时自动分段发送。
    let raw_body = input
        .inline_content
        .unwrap_or("（确认转移后将在此内联完整的上下文存档正文）");
    let body_chars = raw_body.chars().count();
    let archive_ref = input
        .context_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| format!("\n\nHost archive backup (for reference):\n{p}"))
        .unwrap_or_default();

    let single_prompt = format!(
        "[{title} — INLINE CONTEXT]\n\nThis session is now connected to the previous conversation context (delivered inline because the target client cannot directly read the export directory).\n\n{rules_lead}\n\n{source_meta}{rules_section}{archive_ref}\n\nContext type:\n{context_type}\n\nContext covers:\n{context_scope}\n\n<transferred_context>\n{raw_body}\n</transferred_context>\n\nContinue collaborating based on this context. The transferred context is historical reference only. If anything is unclear or missing, ask the user for confirmation. {reply_hint}"
    );
    if single_prompt.chars().count() <= MAX_INLINE_CHARS {
        return BuiltTargetPrompts {
            chunks: vec![single_prompt],
            total_inline_chars: Some(body_chars),
            recommend_summary: false,
        };
    }

    let parts = split_inline_chunks(raw_body, INLINE_CHUNK_CHARS);
    let total = parts.len();
    let mut chunks = Vec::with_capacity(total);
    for (idx, part) in parts.into_iter().enumerate() {
        let part_no = idx + 1;
        if part_no < total {
            chunks.push(format!(
                "[{title} — INLINE PART {part_no}/{total}]\n\nReceiving multi-part transferred context from {}.\n\n{source_meta}\n\n<transferred_context part=\"{part_no}\" total=\"{total}\">\n{part}\n</transferred_context>\n\nWait for the remaining parts ({} more) before taking action. Briefly acknowledge receipt of part {part_no}/{total}. {reply_hint}",
                input.source_label,
                total - part_no
            ));
        } else {
            chunks.push(format!(
                "[{title} — INLINE PART {part_no}/{total} (FINAL)]\n\nThis is the final part of the transferred context.\n\n{rules_lead}\n\n{source_meta}{rules_section}{archive_ref}\n\nContext type:\n{context_type}\n\nContext covers:\n{context_scope}\n\n<transferred_context part=\"{part_no}\" total=\"{total}\">\n{part}\n</transferred_context>\n\nAll {total} parts have been delivered. Continue collaborating based on the complete transferred context. If anything is unclear or missing, ask the user for confirmation. {reply_hint}",
            ));
        }
    }
    BuiltTargetPrompts {
        chunks,
        total_inline_chars: Some(body_chars),
        recommend_summary: true,
    }
}

/// 生成「先写摘要再转移」发给源会话的指令。
pub fn build_summary_prompt(source_caps: &ClientCapabilities, summary_path: Option<&str>) -> String {
    if source_caps.summary_via_file {
        let path = summary_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("（确认后替换为固定目录下 Linger-摘要-….md 的绝对路径）");
        let after_save = match source_caps.reply_channel {
            ReplyChannel::McpWait => {
                "After saving it, continue through normal Linger `wait_for_user_input` so Linger can deliver the target handoff."
            }
            ReplyChannel::NativeOrMcp | ReplyChannel::Native => {
                "After saving it, reply briefly confirming the summary file is updated so Linger can deliver the handoff to the target session."
            }
        };
        format!(
            "[LINGER PRE-TRANSFER — WRITE SUMMARY]\n\nCreate a UTF-8 Markdown handoff summary for the current conversation.\n\nPath:\n{path}\n\nInclude:\n- background and goal\n- completed work and key decisions\n- important files, commands, and technical details\n- constraints, risks, blockers, and open follow-ups\n\nWrite the summary to the path above, replacing any placeholder content. {after_save}"
        )
    } else {
        "[LINGER PRE-TRANSFER — WRITE SUMMARY]\n\nCreate a concise, complete UTF-8 Markdown handoff summary for the current conversation and return it directly in your reply.\n\nInclude:\n- background and goal\n- completed work and key decisions\n- important files, commands, and technical details\n- constraints, risks, blockers, and open follow-ups\n\nLinger will archive your summary and deliver it to the target session once this turn finishes.".into()
    }
}

pub const SUMMARY_PLACEHOLDER: &str =
    "# Linger 转移摘要（占位）\n\n（待助手按会话上下文写完整总结报告后覆盖。）\n";
