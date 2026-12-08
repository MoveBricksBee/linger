//! 把 Grok ACP 的 `session/update` 收成 Linger 能画的几类。

use serde_json::Value;

/// 一次工具更新里带上的文件路径和替换片段。没有路径、也没有新旧文本时不产生。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFile {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mapped {
    Text(String),
    Thought(String),
    Tool {
        id: String,
        /// 没带这个字段就是补丁，不要用缺省名盖掉已有的行。
        title: Option<String>,
        status: Option<String>,
        /// 这一拍没带文件内容就是 `None`，不要把上一拍已经记下的差异清掉。
        file: Option<ToolFile>,
    },
    /// `sessionUpdate = turn_completed`。只用来补思考时长、把缓冲里的正文落盘。
    /// 不当成一次工具，也不取消还开着的 `wait_for_user_input`。
    TurnEnd,
    /// 上游 HTTP 断了，CLI 还在重试，这一轮没有结束。
    Retry {
        attempt: u32,
        max: u32,
        reason: String,
    },
    Ignore,
}

/// 过程行上的重试文案。原因取最后一截，避免把整段 reqwest 错误铺开。
pub fn retry_label(attempt: u32, max: u32, reason: &str) -> String {
    let count = if max > 0 {
        format!("{attempt}/{max}")
    } else if attempt > 0 {
        attempt.to_string()
    } else {
        String::new()
    };
    let why = short_retry_reason(reason);
    match (count.is_empty(), why.is_empty()) {
        (true, true) => "正在重试".to_string(),
        (false, true) => format!("正在重试 {count}"),
        (true, false) => format!("正在重试：{why}"),
        (false, false) => format!("正在重试 {count}：{why}"),
    }
}

fn short_retry_reason(reason: &str) -> String {
    let reason = reason.trim();
    if reason.is_empty() {
        return String::new();
    }
    let tail = reason.rsplit(':').next().unwrap_or(reason).trim();
    let tail = if tail.is_empty() { reason } else { tail };
    let mut out: String = tail.chars().take(80).collect();
    if tail.chars().count() > 80 {
        out.push('…');
    }
    out
}

pub fn session_update_kind(params: &Value) -> &str {
    params
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .get("update")
                .and_then(|u| u.get("sessionUpdate"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
}

fn update_body<'a>(params: &'a Value) -> &'a Value {
    params.get("update").unwrap_or(params)
}

fn text_of(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if let Some(s) = value.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(s) = value.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(arr) = value.as_array() {
        return arr
            .iter()
            .map(text_of)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("");
    }
    if let Some(arr) = value.get("content").and_then(Value::as_array) {
        return arr
            .iter()
            .map(text_of)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

pub fn map_update(params: &Value) -> Mapped {
    let body = update_body(params);
    match session_update_kind(params) {
        "agent_message_chunk" | "agent_message" => {
            let text = body
                .get("content")
                .map(public_message_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| public_message_text(body));
            if text.is_empty() {
                Mapped::Ignore
            } else {
                Mapped::Text(text)
            }
        }
        "agent_thought_chunk" | "agent_thought" => {
            let text = body
                .get("content")
                .map(text_of)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| text_of(body));
            if text.is_empty() {
                Mapped::Ignore
            } else {
                Mapped::Thought(text)
            }
        }
        "tool_call" | "tool_call_update" => {
            let id = body
                .get("toolCallId")
                .or_else(|| body.get("tool_call_id"))
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            // 只认 `title`。`kind` 在 update 里常还在，拿它当名会把「read_file README.md」
            // 改回 `read`。缺字段 = 补丁，留给 upsert 沿用上一行。
            // `use_tool` 是外壳：真正的工具名在 `rawInput.tool_name`。不拆出来的话，
            // 收尾的 `wait_for_user_input` 会一直挂在「正在执行」上。
            let title = tool_title(body);
            let status = body
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            if id.is_empty() && title.is_none() {
                Mapped::Ignore
            } else {
                Mapped::Tool {
                    id: if id.is_empty() {
                        title.clone().unwrap_or_default()
                    } else {
                        id
                    },
                    title,
                    status,
                    file: tool_file(body),
                }
            }
        }
        // 回合结束。思考要补上时长，缓冲里的正文要落盘。
        // 不在这里取消工具：这一拍经常紧挨着还开着的 `wait_for_user_input`。
        "turn_completed" => Mapped::TurnEnd,
        // 连接断了还在重试。不当成回合结束，否则侧栏会在回复落地前变成离线。
        "retry_state" => {
            let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
            if kind != "retrying" {
                Mapped::Ignore
            } else {
                let attempt = body.get("attempt").and_then(Value::as_u64).unwrap_or(0) as u32;
                let max = body
                    .get("max_retries")
                    .or_else(|| body.get("maxRetries"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let reason = body
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                Mapped::Retry {
                    attempt,
                    max,
                    reason,
                }
            }
        }
        _ => Mapped::Ignore,
    }
}

fn public_message_text(value: &Value) -> String {
    if let Some(items) = value.as_array() {
        return items.iter().take(64).map(public_message_text).collect::<Vec<_>>().join("");
    }
    if matches!(value["type"].as_str(), None | Some("content")) && (value["content"].is_array() || value["content"].is_object()) {
        return public_message_text(&value["content"]);
    }
    let links = crate::artifacts::output_links(value);
    if !links.is_empty() { return format!("\n\n{links}\n\n"); }
    text_of(value)
}

/// ACP tool results use the same public-content adapter as ChatGPT/MCP.
/// Never interpret raw JSON strings or input/thinking fields as output.
pub fn output_links(params: &Value) -> String {
    if !matches!(session_update_kind(params), "tool_call" | "tool_call_update") { return String::new(); }
    let body = update_body(params);
    let mut links = crate::artifacts::output_links(&body["content"]);
    crate::artifacts::append_unique_links(&mut links, &crate::artifacts::output_links(body.get("rawOutput").or_else(|| body.get("raw_output")).unwrap_or(&Value::Null)));
    links
}

fn tool_title(body: &Value) -> Option<String> {
    let titled = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let inner = inner_tool_name(body);
    match (titled, inner) {
        (Some(title), Some(inner))
            if title == "use_tool" || inner.contains("wait_for_user_input") =>
        {
            Some(inner)
        }
        (Some(title), _) => Some(title),
        (None, Some(inner)) => Some(inner),
        (None, None) => None,
    }
}

fn inner_tool_name(body: &Value) -> Option<String> {
    let raw = body.get("rawInput").or_else(|| body.get("raw_input"))?;
    if let Some(text) = raw.as_str() {
        let parsed = serde_json::from_str::<Value>(text).ok()?;
        return tool_name_field(&parsed);
    }
    tool_name_field(raw)
}

fn tool_name_field(obj: &Value) -> Option<String> {
    obj.get("tool_name")
        .or_else(|| obj.get("toolName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 映射之后的标题是不是真的 `linger__wait_for_user_input`。
///
/// 搜索工具的展示标题会带上查询词。`title` 正好是 `wait_for_user_input`，
/// 或句子里夹了这几个字，都不是这条等待。把它当成等待的话，后面的 `completed`
/// 会把还开着的真等待从文件尾判断里抹掉，重启就变成回复中。
fn is_wait_title(title: &str) -> bool {
    title
        .to_ascii_lowercase()
        .contains("linger__wait_for_user_input")
}

/// 这一拍是不是等待。参数里的 `tool_name` 优先于展示标题。
///
/// 搜索可以把标题改成完整的 `linger__wait_for_user_input`。只看标题的话，
/// 它的 `completed` 会把还开着的真等待从文件尾判断里抹掉。
fn tool_is_wait(
    params: &Value,
    id: &str,
    title: Option<&str>,
    known: &mut std::collections::HashMap<String, bool>,
) -> bool {
    if let Some(inner) = inner_tool_name(update_body(params)) {
        let wait = is_wait_title(&inner);
        if !id.is_empty() {
            known.insert(id.to_string(), wait);
        }
        return wait;
    }
    if !id.is_empty() {
        if let Some(wait) = known.get(id).copied() {
            return wait;
        }
    }
    let wait = title.is_some_and(is_wait_title);
    if !id.is_empty() {
        known.insert(id.to_string(), wait);
    }
    wait
}

/// 记下这只工具是不是等待，并返回 `(是等待, 这一拍已经结束)`。
///
/// 不是工具更新时返回 `None`。同一个 id 先见过 `tool_name` 之后，只带标题的
/// 完成行也沿用那个名字。
pub fn remember_tool_wait(
    params: &Value,
    known: &mut std::collections::HashMap<String, bool>,
) -> Option<(bool, bool)> {
    let Mapped::Tool { id, title, status, .. } = map_update(params) else {
        return None;
    };
    let is_wait = tool_is_wait(params, &id, title.as_deref(), known);
    Some((is_wait, status_is_terminal(status.as_deref())))
}

/// 这一拍是还开着的 `wait_for_user_input`，并且参数里带着要展示的回复。
/// 状态已经结束、或正文是空的，返回 None。
pub fn open_wait_text(params: &Value) -> Option<String> {
    let body = update_body(params);
    let Mapped::Tool { id, title, status, .. } = map_update(params) else {
        return None;
    };
    let mut known = std::collections::HashMap::new();
    if !tool_is_wait(params, &id, title.as_deref(), &mut known) {
        return None;
    }
    if status_is_terminal(status.as_deref()) {
        return None;
    }
    tool_input_message(body).filter(|text| !text.trim().is_empty())
}

/// 一份 `updates.jsonl` 里等待工具走到了哪一步。
///
/// `open` 只看工具还没结束，不要求能抽出正文。抽不出正文时
/// [`trailing_open_wait`] 仍是 `None`，但重启不能因此把已经挂上的等待摘掉。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitToolTail {
    pub saw: bool,
    pub open: bool,
    pub ts: i64,
    pub text: String,
}

pub fn wait_tool_tail(lines: &[(i64, Value)]) -> WaitToolTail {
    let mut saw = false;
    let mut open_id: Option<String> = None;
    let mut open_text = String::new();
    let mut open_ts: i64 = 0;
    // 同一个工具先出现真名，后面的展示标题改成查询词也不能把它算成等待。
    let mut known: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for (ts, params) in lines {
        let kind = session_update_kind(params);
        if kind != "tool_call" && kind != "tool_call_update" {
            continue;
        }
        let Mapped::Tool {
            id, title, status, ..
        } = map_update(params)
        else {
            continue;
        };
        let is_wait = tool_is_wait(params, &id, title.as_deref(), &mut known);
        let terminal = status_is_terminal(status.as_deref());
        if is_wait {
            saw = true;
        }
        if is_wait && !terminal {
            let same = open_id.as_deref() == Some(id.as_str());
            if !same {
                open_ts = *ts;
            }
            if let Some(text) = tool_input_message(update_body(params)) {
                if !text.trim().is_empty() {
                    open_text = text;
                } else if !same {
                    open_text.clear();
                }
            } else if !same {
                open_text.clear();
            }
            open_id = Some(id);
        } else if terminal && open_id.as_deref() == Some(id.as_str()) {
            open_id = None;
            open_text.clear();
            open_ts = 0;
        }
    }
    WaitToolTail {
        saw,
        open: open_id.is_some(),
        ts: open_ts,
        text: open_text,
    }
}

/// 一份 `updates.jsonl` 回放完，最后还开着的那条等待的回复。已经结束的不算。
///
/// 返回 `(首次见到这条等待的时间戳, 正文)`。catchup 用时间戳记
/// [`crate::wait::WaitState::note_model_wait_open_at`]，过期的等待不会把侧栏点成「回复中」。
pub fn trailing_open_wait(lines: &[(i64, Value)]) -> Option<(i64, String)> {
    let tail = wait_tool_tail(lines);
    let text = tail.text.trim();
    if tail.open && !text.is_empty() {
        Some((tail.ts, text.to_string()))
    } else {
        None
    }
}

/// [`trailing_open_wait`] 的正文。单测与只关心文案的调用方用这个。
pub fn trailing_open_wait_text(lines: &[(i64, Value)]) -> Option<String> {
    trailing_open_wait(lines).map(|(_, text)| text)
}

/// 开着的等待之后又出现了正文、思考或别的工具。模型已经离开「等用户」往下做了。
pub fn work_after_open_wait(lines: &[(i64, Value)]) -> bool {
    let mut open = false;
    let mut work = false;
    let mut known = std::collections::HashMap::new();
    for (_, params) in lines {
        match map_update(params) {
            Mapped::Ignore | Mapped::TurnEnd => {}
            Mapped::Retry { .. } => {
                if open {
                    work = true;
                }
            }
            Mapped::Text(text) | Mapped::Thought(text) => {
                if open && !text.trim().is_empty() {
                    work = true;
                }
            }
            Mapped::Tool { id, title, status, .. } => {
                let is_wait = tool_is_wait(params, &id, title.as_deref(), &mut known);
                let terminal = status_is_terminal(status.as_deref());
                if is_wait && !terminal {
                    open = true;
                    work = false;
                } else if is_wait && terminal {
                    open = false;
                    work = false;
                } else if open {
                    work = true;
                }
            }
        }
    }
    open && work
}

/// 文件停在还开着的等待上，后面没有新的执行。重启后这是「等待回复」，不是「回复中」。
pub fn settled_on_open_wait(lines: &[(i64, Value)]) -> bool {
    trailing_open_wait(lines).is_some() && !work_after_open_wait(lines)
}

/// 回放完之后，这一轮是不是还在执行（还没轮到等用户）。
///
/// 未结束的普通工具、或回合结束之后又冒出来的正文 / 思考，算还在执行。
/// 末尾只剩开着的 `wait_for_user_input` 不算：那是在等用户，不是还在跑。
pub fn trailing_execution_open(lines: &[(i64, Value)]) -> bool {
    let mut tools: std::collections::HashMap<String, (bool, bool)> =
        std::collections::HashMap::new();
    let mut known = std::collections::HashMap::new();
    let mut prose_open = false;
    let mut retry_open = false;
    for (_, params) in lines {
        match map_update(params) {
            Mapped::Ignore => {}
            Mapped::TurnEnd => {
                prose_open = false;
                retry_open = false;
            }
            Mapped::Retry { .. } => {
                prose_open = false;
                retry_open = true;
            }
            Mapped::Text(text) | Mapped::Thought(text) => {
                retry_open = false;
                if !text.trim().is_empty() {
                    prose_open = true;
                }
            }
            Mapped::Tool {
                id, title, status, ..
            } => {
                prose_open = false;
                retry_open = false;
                if id.is_empty() {
                    continue;
                }
                let is_wait = tool_is_wait(params, &id, title.as_deref(), &mut known);
                tools.insert(id, (is_wait, status_is_terminal(status.as_deref())));
            }
        }
    }
    retry_open
        || prose_open
        || tools
            .values()
            .any(|(is_wait, terminal)| !is_wait && !terminal)
}

const PREVIEW_TEXT_CAP: usize = 120_000;

fn tool_file(body: &Value) -> Option<ToolFile> {
    if let Some(file) = diff_content_file(body) {
        return Some(file);
    }
    raw_input_file(body)
}

fn diff_content_file(body: &Value) -> Option<ToolFile> {
    let items = body.get("content")?.as_array()?;
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        let path = item.get("path").and_then(Value::as_str).unwrap_or("");
        let old_text = text_field(item, &["oldText", "old_text", "old_string"]);
        let new_text = text_field(item, &["newText", "new_text", "new_string"]);
        return finish_file(path, old_text, new_text, body);
    }
    None
}

fn raw_input_file(body: &Value) -> Option<ToolFile> {
    let raw = body.get("rawInput").or_else(|| body.get("raw_input"))?;
    let owned;
    let obj = if let Some(text) = raw.as_str() {
        owned = serde_json::from_str::<Value>(text).ok()?;
        &owned
    } else {
        raw
    };
    let path = [
        "file_path",
        "filePath",
        "path",
        "target_file",
        "targetFile",
        "relativeWorkspacePath",
    ]
    .iter()
    .find_map(|key| obj.get(*key).and_then(Value::as_str))
    .unwrap_or("");
    let old_text = text_field(obj, &["old_string", "oldString", "oldText", "old_text"]);
    let new_text = text_field(obj, &["new_string", "newString", "newText", "new_text"]);
    finish_file(path, old_text, new_text, body)
}

fn finish_file(path: &str, old_text: String, new_text: String, body: &Value) -> Option<ToolFile> {
    let mut path = clean_tool_path(path);
    if path.is_empty() {
        path = body
            .get("title")
            .and_then(Value::as_str)
            .map(path_from_title)
            .unwrap_or_default();
    }
    if path.is_empty() && old_text.is_empty() && new_text.is_empty() {
        return None;
    }
    Some(ToolFile {
        path,
        old_text,
        new_text,
    })
}

fn text_field(obj: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = obj.get(*key).and_then(Value::as_str) {
            return cap_preview_text(text);
        }
    }
    String::new()
}

fn cap_preview_text(text: &str) -> String {
    if text.len() <= PREVIEW_TEXT_CAP {
        return text.to_string();
    }
    let mut end = PREVIEW_TEXT_CAP;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn clean_tool_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('`')
        .trim()
        .trim_matches('"')
        .trim()
        .to_string()
}

fn path_from_title(title: &str) -> String {
    let Some(start) = title.find('`') else {
        return String::new();
    };
    let rest = &title[start + 1..];
    let Some(end) = rest.find('`') else {
        return String::new();
    };
    let path = clean_tool_path(&rest[..end]);
    if path.contains('\\') || path.contains('/') || path.contains('.') {
        path
    } else {
        String::new()
    }
}

/// 这一拍是已经结束的 `wait_for_user_input`。开着的等待不算。
pub fn is_closed_wait(params: &Value) -> bool {
    let Mapped::Tool { id, title, status, .. } = map_update(params) else {
        return false;
    };
    let mut known = std::collections::HashMap::new();
    let is_wait = tool_is_wait(params, &id, title.as_deref(), &mut known);
    is_wait && status_is_terminal(status.as_deref())
}

fn status_is_terminal(status: Option<&str>) -> bool {
    matches!(
        status.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some(
            "completed"
                | "complete"
                | "done"
                | "error"
                | "failed"
                | "cancelled"
                | "canceled"
                | "success"
        )
    )
}

fn tool_input_message(body: &Value) -> Option<String> {
    let raw = body.get("rawInput").or_else(|| body.get("raw_input"))?;
    let owned;
    let obj = if let Some(text) = raw.as_str() {
        owned = serde_json::from_str::<Value>(text).ok()?;
        &owned
    } else {
        raw
    };
    let input = obj
        .get("tool_input")
        .or_else(|| obj.get("toolInput"))
        .unwrap_or(obj);
    let message = input.get("message").and_then(Value::as_str).unwrap_or("");
    let prompt = input.get("prompt").and_then(Value::as_str).unwrap_or("");
    let text = if message.trim().is_empty() {
        prompt
    } else {
        message
    };
    let images = input.get("images").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let text = crate::artifacts::body_with_images(text.trim(), images);
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 外部 CLI 还在干活。`wait_for_user_input` 和 `turn_completed` 都不算：
/// 那一拍队列自己会变成「等待回复」，这里再点亮会把等人回的会话画成「回复中」。
/// 不带名字的状态补丁、以及还没拆开的 `use_tool` 外壳也不算。答复挂上之后，
/// 上一只工具的 `completed` 经常晚到，把它当成还在写会让下一句再进待发队列。
pub fn counts_as_external_work(mapped: &Mapped) -> bool {
    match mapped {
        Mapped::Ignore | Mapped::TurnEnd => false,
        Mapped::Retry { .. } => true,
        Mapped::Text(text) | Mapped::Thought(text) => !text.trim().is_empty(),
        Mapped::Tool { title, .. } => {
            let Some(name) = title
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                return false;
            };
            let name = name.to_ascii_lowercase();
            name != "use_tool" && !is_wait_title(&name)
        }
    }
}

/// 和 [`counts_as_external_work`] 一样，但这一拍自己带了 `tool_name` 时以它为准。
/// 展示标题改成等待的全名，不能把一次搜索当成等待。
pub fn update_counts_as_external_work(params: &Value, mapped: &Mapped) -> bool {
    if let Mapped::Tool { .. } = mapped {
        if let Some(inner) = inner_tool_name(update_body(params)) {
            let name = inner.to_ascii_lowercase();
            if name != "use_tool" && !is_wait_title(&name) {
                return true;
            }
        }
    }
    counts_as_external_work(mapped)
}

pub fn acp_session_id(params: &Value) -> Option<&str> {
    params.get("sessionId").and_then(Value::as_str).or_else(|| {
        params
            .get("update")
            .and_then(|u| u.get("sessionId"))
            .and_then(Value::as_str)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_outputs_survive_acp_messages_tools_and_wait_attachments() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-acp-output-"));
        crate::artifacts::with_test_root(&root, || {
            let image = serde_json::json!({"type":"image","mimeType":"image/png","data":"aGVsbG8="});
            let event = serde_json::json!({"update":{"sessionUpdate":"agent_message_chunk","content":[{"type":"text","text":"已完成"},image]}});
            let Mapped::Text(text) = map_update(&event) else { panic!("image message was discarded") };
            assert!(text.starts_with("已完成")); assert!(text.contains(crate::artifacts::PREFIX));
            let thought = serde_json::json!({"sessionUpdate":"agent_thought_chunk","content":image});
            assert_eq!(map_update(&thought), Mapped::Ignore);
            assert!(output_links(&thought).is_empty());
            let tool = serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":"render-1","status":"completed","content":[{"type":"content","content":image}]});
            let links = output_links(&tool); assert_eq!(links.matches(crate::artifacts::PREFIX).count(), 1);
            let mut process = super::super::grok_process::SessionProcess::default();
            process.apply_with_output(&map_update(&tool), &links, 100);
            process.apply_with_output(&map_update(&tool), &links, 101);
            let rows = process.bubbles().iter().filter(|row| row["bubbleId"] == "goutput-render-1").collect::<Vec<_>>();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["text"].as_str().unwrap().matches(crate::artifacts::PREFIX).count(), 1);
            let wait = serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"wait","title":"mcp__linger__wait_for_user_input","rawInput":{"message":"","images":[{"name":"图片.png","mimeType":"image/png","data":"aGVsbG8="}]}});
            assert!(open_wait_text(&wait).unwrap().contains(crate::artifacts::PREFIX));
        });
        std::fs::remove_dir_all(root).unwrap();
    }
    use serde_json::json;

    #[test]
    fn maps_flat_and_nested_message_chunks() {
        assert_eq!(
            map_update(&json!({
                "sessionId": "s",
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "pong" }
            })),
            Mapped::Text("pong".into())
        );
        assert_eq!(
            map_update(&json!({
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "text": "hi" }
                }
            })),
            Mapped::Text("hi".into())
        );
    }

    #[test]
    fn maps_tool_calls() {
        match map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "read_file README.md",
            "status": "completed"
        })) {
            Mapped::Tool {
                id,
                title,
                status,
                file,
            } => {
                assert_eq!(id, "c1");
                assert_eq!(title.as_deref(), Some("read_file README.md"));
                assert_eq!(status.as_deref(), Some("completed"));
                assert!(file.is_none());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            map_update(&json!({ "sessionUpdate": "available_commands_update" })),
            Mapped::Ignore
        );
    }

    #[test]
    fn use_tool_wait_keeps_the_inner_tool_name() {
        match map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-wait",
            "title": "use_tool",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "好了" }
            }
        })) {
            Mapped::Tool {
                id,
                title,
                status,
                file,
            } => {
                assert_eq!(id, "c-wait");
                assert_eq!(title.as_deref(), Some("linger__wait_for_user_input"));
                assert_eq!(status, None);
                assert!(file.is_none());
            }
            other => panic!("{other:?}"),
        }
        match map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-read",
            "title": "read_file",
            "rawInput": { "tool_name": "read_file", "target_file": "a.rs" }
        })) {
            Mapped::Tool { title, .. } => assert_eq!(title.as_deref(), Some("read_file")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_wait_tool_is_not_external_work() {
        let wait = map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-wait",
            "title": "use_tool",
            "rawInput": { "tool_name": "linger__wait_for_user_input" }
        }));
        let read = map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-read",
            "title": "read_file"
        }));
        assert!(!counts_as_external_work(&wait));
        assert!(counts_as_external_work(&read));
        assert!(counts_as_external_work(&Mapped::Text("还在写".into())));
        assert!(!counts_as_external_work(&Mapped::Ignore));
        assert!(!counts_as_external_work(&Mapped::TurnEnd));
        let finished = map_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c-read",
            "status": "completed"
        }));
        assert!(
            !counts_as_external_work(&finished),
            "没带名字的完成补丁不是新的一轮"
        );
        let shell = map_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c-wait",
            "title": "use_tool",
            "status": "completed"
        }));
        assert!(!counts_as_external_work(&shell));
    }

    #[test]
    fn turn_completed_ends_the_turn_and_other_markers_stay_ignored() {
        assert_eq!(
            map_update(&json!({
                "sessionUpdate": "turn_completed",
                "stop_reason": "end_turn"
            })),
            Mapped::TurnEnd
        );
        assert_eq!(
            map_update(&json!({
                "update": {
                    "sessionUpdate": "turn_completed",
                    "stop_reason": "cancelled"
                }
            })),
            Mapped::TurnEnd
        );
        assert_eq!(
            map_update(&json!({ "sessionUpdate": "available_commands_update" })),
            Mapped::Ignore
        );
        assert_eq!(
            map_update(&json!({ "sessionUpdate": "retry_state", "type": "idle" })),
            Mapped::Ignore
        );
        assert_eq!(
            map_update(&json!({ "sessionUpdate": "plan" })),
            Mapped::Ignore
        );
        assert!(!counts_as_external_work(&Mapped::TurnEnd));
    }

    #[test]
    fn a_network_retry_keeps_the_turn_open_until_it_ends() {
        let retry = json!({
            "update": {
                "sessionUpdate": "retry_state",
                "type": "retrying",
                "attempt": 2,
                "max_retries": 15,
                "reason": "request error: error sending request for url (https://cli-chat-proxy.grok.com/v1/responses): client error (Connect): tls handshake eof"
            }
        });
        assert_eq!(
            map_update(&retry),
            Mapped::Retry {
                attempt: 2,
                max: 15,
                reason: "request error: error sending request for url (https://cli-chat-proxy.grok.com/v1/responses): client error (Connect): tls handshake eof".into(),
            }
        );
        assert_eq!(
            retry_label(2, 15, "client error (Connect): tls handshake eof"),
            "正在重试 2/15：tls handshake eof"
        );
        assert!(counts_as_external_work(&map_update(&retry)));
        let done_tool = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "completed"
        });
        assert!(
            trailing_execution_open(&[(1, done_tool.clone()), (2, retry.clone())]),
            "工具都完成了，重试还开着，这一轮没结束"
        );
        assert!(
            !trailing_execution_open(&[
                (1, done_tool),
                (2, retry),
                (3, json!({ "sessionUpdate": "turn_completed" })),
            ]),
            "回合结束之后不再因为刚才的重试算还在执行"
        );
    }

    #[test]
    fn open_wait_text_reads_the_tool_message_and_ignores_a_finished_call() {
        let open = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-wait",
            "title": "use_tool",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "已经发到线上" }
            }
        });
        assert_eq!(open_wait_text(&open).as_deref(), Some("已经发到线上"));
        let done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c-wait",
            "title": "linger__wait_for_user_input",
            "status": "completed",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "已经发到线上" }
            }
        });
        assert_eq!(open_wait_text(&done), None);
        let lines = [(1, open), (2, done)];
        assert_eq!(trailing_open_wait_text(&lines), None);
        let still = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c2",
            "title": "use_tool",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "还在等" }
            }
        });
        assert_eq!(
            trailing_open_wait_text(&[
                (1, still.clone()),
                (
                    2,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "c2",
                        "status": "completed"
                    })
                )
            ]),
            None
        );
        assert_eq!(
            trailing_open_wait_text(&[(1, still.clone())]).as_deref(),
            Some("还在等")
        );
        assert_eq!(
            trailing_open_wait(&[
                (10, still.clone()),
                (
                    20,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "c2",
                        "title": "use_tool",
                        "rawInput": {
                            "tool_name": "linger__wait_for_user_input",
                            "tool_input": { "message": "还在等，补一句" }
                        }
                    })
                )
            ]),
            Some((10, "还在等，补一句".into())),
            "同一条等待的后续补丁保留首次见到的时间戳"
        );
    }

    #[test]
    fn trailing_execution_open_keeps_an_unfinished_tool_and_ignores_a_wait() {
        let tool = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "pending"
        });
        assert!(trailing_execution_open(&[(1, tool.clone())]));
        let done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "completed"
        });
        assert!(!trailing_execution_open(&[(1, tool), (2, done.clone())]));
        assert!(!trailing_execution_open(&[(
            3,
            json!({ "sessionUpdate": "turn_completed" })
        )]));
        let wait = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": { "tool_name": "linger__wait_for_user_input" }
        });
        assert!(
            !trailing_execution_open(&[(1, done), (2, wait)]),
            "开着的等待不是还在执行"
        );
        assert!(trailing_execution_open(&[(
            1,
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "text": "还在想" }
            })
        )]));
    }

    #[test]
    fn an_unfinished_tool_before_an_open_wait_stays_waiting() {
        let tool = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "pending"
        });
        let wait = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "方案已经写好" }
            }
        });
        let waiting = vec![(1, tool.clone()), (2, wait.clone())];
        assert!(settled_on_open_wait(&waiting));
        assert!(!work_after_open_wait(&waiting));
        let moved = vec![
            (1, tool),
            (2, wait),
            (
                3,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t2",
                    "title": "read_file",
                    "status": "pending"
                }),
            ),
        ];
        assert!(work_after_open_wait(&moved));
        assert!(!settled_on_open_wait(&moved));
        let tail = wait_tool_tail(&moved);
        assert!(tail.saw && tail.open, "后面又有工具时，等待工具本身还开着");
    }

    #[test]
    fn a_search_title_that_mentions_wait_does_not_close_the_real_wait() {
        let wait = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "方案已经写好" }
            }
        });
        let grep_open = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g",
            "title": "wait_for_user_input",
            "status": "pending"
        });
        let grep_done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g",
            "title": "wait_for_user_input",
            "status": "completed"
        });
        let lines = vec![(1, wait), (2, grep_open), (3, grep_done)];
        let tail = wait_tool_tail(&lines);
        assert!(tail.saw && tail.open);
        assert_eq!(
            trailing_open_wait(&lines).map(|(_, text)| text),
            Some("方案已经写好".into())
        );
        assert!(
            work_after_open_wait(&lines),
            "展示标题不是等待，完成它不能把真等待关掉"
        );
    }

    #[test]
    fn a_search_titled_with_the_full_wait_name_does_not_close_the_real_wait() {
        let wait = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "方案已经写好" }
            }
        });
        let grep_open = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "g",
            "title": "linger__wait_for_user_input",
            "status": "pending",
            "rawInput": { "tool_name": "grep" }
        });
        let grep_done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g",
            "title": "linger__wait_for_user_input",
            "status": "completed"
        });
        let lines = vec![(1, wait), (2, grep_open.clone()), (3, grep_done)];
        let tail = wait_tool_tail(&lines);
        assert!(tail.saw && tail.open);
        assert_eq!(
            trailing_open_wait(&lines).map(|(_, text)| text),
            Some("方案已经写好".into())
        );
        assert!(work_after_open_wait(&lines));
        assert!(!trailing_execution_open(&lines));
        assert!(open_wait_text(&lines[0].1).is_some());
        assert!(open_wait_text(&grep_open).is_none());
        assert!(update_counts_as_external_work(
            &grep_open,
            &map_update(&grep_open)
        ));
        let grep_closed = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g",
            "title": "linger__wait_for_user_input",
            "status": "completed",
            "rawInput": { "tool_name": "grep" }
        });
        assert!(!is_closed_wait(&grep_closed));
        let mut known = std::collections::HashMap::new();
        assert_eq!(
            remember_tool_wait(&grep_open, &mut known),
            Some((false, false))
        );
        let done_only = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g",
            "title": "linger__wait_for_user_input",
            "status": "completed"
        });
        assert_eq!(
            remember_tool_wait(&done_only, &mut known),
            Some((false, true)),
            "同一只工具只剩标题时，也要沿用之前的 tool_name"
        );
    }

    #[test]
    fn an_open_wait_without_text_is_still_open() {
        let bare = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": { "tool_name": "linger__wait_for_user_input" }
        });
        let lines = vec![(1, bare)];
        let tail = wait_tool_tail(&lines);
        assert!(tail.saw && tail.open);
        assert!(trailing_open_wait(&lines).is_none());

        let tool = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "pending"
        });
        let with_text = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "pending",
            "rawInput": {
                "tool_name": "linger__wait_for_user_input",
                "tool_input": { "message": "方案已经写好" }
            }
        });
        let late = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "read_file",
            "status": "completed"
        });
        let still = vec![(1, tool), (2, with_text.clone()), (3, late)];
        assert!(wait_tool_tail(&still).open);
        assert!(trailing_open_wait(&still).is_some());

        let finished = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "w",
            "title": "use_tool",
            "status": "completed",
            "rawInput": { "tool_name": "linger__wait_for_user_input" }
        });
        let closed = vec![(2, with_text), (4, finished)];
        let tail = wait_tool_tail(&closed);
        assert!(tail.saw && !tail.open);
        assert!(trailing_open_wait(&closed).is_none());
        assert!(!wait_tool_tail(&[(
            1,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "text": "hi" }
            })
        )])
        .saw);
    }

    #[test]
    fn maps_a_search_replace_and_a_diff_content_into_a_file() {
        match map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c-edit",
            "title": "search_replace",
            "rawInput": {
                "file_path": "src/a.rs",
                "old_string": "let a = 1;",
                "new_string": "let a = 2;"
            }
        })) {
            Mapped::Tool { file, .. } => {
                let file = file.expect("search_replace 该带上文件");
                assert_eq!(file.path, "src/a.rs");
                assert_eq!(file.old_text, "let a = 1;");
                assert_eq!(file.new_text, "let a = 2;");
            }
            other => panic!("{other:?}"),
        }
        match map_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c-edit",
            "status": "completed",
            "content": [{
                "type": "diff",
                "path": "`src/b.rs`",
                "oldText": "",
                "newText": "fn b() {}\n"
            }]
        })) {
            Mapped::Tool { title, file, .. } => {
                assert!(title.is_none());
                let file = file.expect("diff content 该带上文件");
                assert_eq!(file.path, "src/b.rs");
                assert_eq!(file.old_text, "");
                assert_eq!(file.new_text, "fn b() {}\n");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_tool_update_without_title_does_not_invent_one() {
        match map_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c1",
            "status": "completed"
        })) {
            Mapped::Tool {
                id,
                title,
                status,
                file,
            } => {
                assert_eq!(id, "c1");
                assert_eq!(title, None);
                assert_eq!(status.as_deref(), Some("completed"));
                assert!(file.is_none());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn maps_thought_chunks() {
        assert_eq!(
            map_update(&json!({
                "sessionId": "s",
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "先看" }
            })),
            Mapped::Thought("先看".into())
        );
        assert_eq!(
            map_update(&json!({
                "sessionId": "s",
                "sessionUpdate": "agent_thought_chunk",
                "content": [{ "type": "text", "text": "先" }, { "type": "text", "text": "看" }]
            })),
            Mapped::Thought("先看".into())
        );
    }
}
