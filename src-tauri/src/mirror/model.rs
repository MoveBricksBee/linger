//! 气泡 → 一步过程。
//!
//! 映射表是**逆向出来的内部字段**，Cursor 没有任何兼容承诺（实测于当前版本）：
//!
//! | `(type, capabilityType)` | 是什么 |
//! |---|---|
//! | `(1, –)`  | 用户消息 |
//! | `(2, 30)` | 思考 |
//! | `(2, 15)` | 工具调用 |
//! | `(2, –)`  | 助手正文 |
//!
//! 所以这里认不出来的一律记进 [`Digest::unknown`]，由上层判「是不是 Cursor 升级了」。
//! 安静地丢掉认不出的气泡是最坏的做法：界面上会显示一个空面板，
//! 而用户会把它读成「这个任务没干活」。

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde_json::{json, Value};

/// 用户消息。
const TYPE_USER: i64 = 1;
/// 助手侧的气泡，具体是哪一种看 `capabilityType`。
const TYPE_ASSISTANT: i64 = 2;
const CAP_TOOL: i64 = 15;
const CAP_THINK: i64 = 30;

/// 工具的终态。实测取到过 `completed` / `error`，进行中是 `loading`。
const STATUS_COMPLETED: &str = "completed";
const STATUS_ERROR: &str = "error";
const STATUS_CANCELLED: &str = "cancelled";

/// 截断长度。**截断在后端做**：一个对话 13 MB，单条 `result` 可以是几百 KB，
/// 整份塞进事件既撑爆前端内存，也把模型的原始推理原样搬了一遍。
///
/// 上限**按 kind 分别定**，不是一个数管到底：一次完整回答与一条工具参数的合理长度
/// 差一个数量级，同一个 400 要么把回答砍成一行，要么把几百 KB 的 result 放进来。
const THINK_LIMIT: usize = 400;
/// 用户在 Cursor 里敲的那条。镜像里它是右侧一个气泡，长文照原样铺会把过程挤没，
/// 而它在 Cursor 界面上本来就在，不是唯一来源——维持 400。
const USER_TEXT_LIMIT: usize = 400;
/// **助手正文**：这一段是「结论」，用户要的就是把它完整镜像过来，不能按 400 砍。
///
/// 8000 是实测出来的（探针
/// `store::tests::how_long_are_assistant_replies_and_do_they_repeat_the_chat_bubble`，
/// 本机最大的 40 个对话共 13508 条正文气泡）：p50=47、p90=281、p99=2258、**max=5514**。
/// 超过 4000 的 5 条、超过 8000 的**一条都没有**。
///
/// 为什么不是 4000：**再放宽一倍几乎不要钱**。实测一屏 200 步的正文码点
/// 4000 档是 4600、8000 档是 4615——差 15 个码点，因为超过 4000 的只有 5/13508。
/// 花不了什么就把「截断」这件事从常态变成异常，那就别在 0.04% 上省。
///
/// 载荷代价量过：正文步占全部气泡的 13.5%，一屏 200 步约 27 条正文，
/// 这一屏的正文码点从 2452（旧的 400）涨到 4615（+2163，CJK 约 +6.3 KB），
/// 对照整屏 163 KB 是 +4%；增量推送每轮通常只带一条新正文。
///
/// 上限本身不能去掉：它挡的不是「长回答」，是「某个气泡里躺着几百 KB」。
const REPLY_TEXT_LIMIT: usize = 8_000;
const PARAMS_LIMIT: usize = 200;
const RESULT_LIMIT: usize = 200;
/// 搜索的查询词比命令短得多，给足 80 个字就够，长了会把那一行顶开。
const PATTERN_LIMIT: usize = 80;
/// 参数 JSON 文本超过这个长度就不解析了，理由见 [`as_object_ish`]。
const ARGS_PARSE_LIMIT: usize = 32 * 1024;
/// 展开体（点开一步之后看的那一份）的文本上限。行内摘要照旧走上面的小限——
/// 展开体是**按需单取**的（`mirror_step_body`，点一次取一个气泡），不进 250ms
/// 的快照推送，给得起大一号；但上限本身不能没有，理由与 [`RESULT_LIMIT`] 相同。
const BODY_TEXT_LIMIT: usize = 4_000;
/// 展开的差异最多带多少行。200 行已经比一屏多得多，再长该去编辑器里看。
const DIFF_LINES_LIMIT: usize = 200;
/// 差异单行截断。压缩产物一行几千字不少见，铺出来会把差异块撑爆。
const DIFF_LINE_LIMIT: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    User,
    Think,
    Tool,
    Text,
}

impl StepKind {
    fn as_str(self) -> &'static str {
        match self {
            StepKind::User => "user",
            StepKind::Think => "think",
            StepKind::Tool => "tool",
            StepKind::Text => "text",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub bubble_id: String,
    pub kind: StepKind,
    /// 一行就能看完的抬头：工具名 / 「思考」/「回复」/「你」。
    pub label: String,
    /// 截断后的细节。
    pub detail: String,
    /// 仅工具：`completed` / `error` / `cancelled` / 进行中。
    pub status: Option<String>,
    /// 仅思考：想了多久。
    pub duration_ms: Option<i64>,
    /// 仅文件修改类工具：这一步加了多少行。取不到就是 `None`（见 [`edit_line_counts`]）。
    pub added: Option<i64>,
    /// 仅文件修改类工具：删了多少行。
    pub removed: Option<i64>,
    /// 点开这一步还有没有更多可看（逐行差异 / 完整输出 / 完整思考）。
    /// 判据必须与 [`expanded_body`] 一一对应：亮了点不开是骗人，点得开没亮是藏着。
    pub expandable: bool,
    /// 思考超过行内上限时留下的较长稿。不进快照（`to_json` 仍只推截断的 `detail`），
    /// 专给 `mirror_step_body` 在库里没有全文时回退。
    pub full_detail: Option<String>,
    /// Grok 工具更新里的逐行差异。不进快照（一份改动能有上百行），
    /// 只在点开 / 悬停时经 `mirror_step_body` 取。
    pub preview: Option<Value>,
    /// ISO-8601，用来排序。字典序即时间序。
    pub created_at: String,
    /// 来自补丁内存流、库版本还没落地的临时步。库版本替换它时保留
    /// [`Self::created_at`]（首次见到的时刻），否则定稿那一下这一行会往后跳。
    pub live: bool,
    /// 按工具类型的结构化摘要，给前端选组件。`None` = 走通用行。
    ///
    /// `serde_json::Value` 没有 `Eq`（里面可以是浮点），所以本结构只留 `PartialEq`。
    pub facet: Option<Value>,
}

impl Step {
    /// 这一步还会不会再变。
    ///
    /// 实测：Cursor **起手就把工具气泡按 `loading` 落库，跑完再原地改写同一个气泡**
    /// 补上 `completed`/`error` 与 `result`（30 秒的观测里抓到 4 次 `loading → completed`，
    /// 按种类统计的回写清一色是 `tool`，思考与正文都是一次写定）。
    ///
    /// 所以增量不能对工具「读一次就再也不看」——那样界面上那一步会永远转不完。
    /// 没见过的 status 一律当没落定：宁可多读几次，也不要冻住一步。
    pub fn is_settled(&self) -> bool {
        match self.kind {
            // 思考想完才补 `thinkingDurationMs`。没时长就当还在写——否则库里先落一截，
            // 内存流后面的字会被 `ingest_stream` 当定稿丢掉，打字机卡死在第一截。
            StepKind::Think => self.duration_ms.is_some(),
            StepKind::Tool => matches!(
                self.status.as_deref(),
                Some(STATUS_COMPLETED) | Some(STATUS_ERROR) | Some(STATUS_CANCELLED)
            ),
            StepKind::User | StepKind::Text => true,
        }
    }

    /// 这一步是被掐掉的，不是正常跑完。Cursor 点停止后工具常落成 `error`。
    pub fn is_aborted(&self) -> bool {
        self.kind == StepKind::Tool
            && matches!(
                self.status.as_deref(),
                Some(STATUS_ERROR) | Some(STATUS_CANCELLED)
            )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "bubbleId": self.bubble_id,
            "kind": self.kind.as_str(),
            "label": self.label,
            "detail": self.detail,
            "status": self.status,
            "durationMs": self.duration_ms,
            "added": self.added,
            "removed": self.removed,
            "expandable": self.expandable,
            "createdAt": self.created_at,
            "live": self.live,
            "facet": self.facet,
        })
    }

    /// 内容是否一样——不算 `live` / `created_at`。内存流改写临时步、库版本定稿时
    /// 这两项本来就会变，拿它们判「变没变」会每帧都推。
    pub fn same_content(&self, other: &Self) -> bool {
        self.bubble_id == other.bubble_id
            && self.kind == other.kind
            && self.label == other.label
            && self.detail == other.detail
            && self.status == other.status
            && self.duration_ms == other.duration_ms
            && self.added == other.added
            && self.removed == other.removed
            && self.expandable == other.expandable
            && self.full_detail == other.full_detail
            && self.preview == other.preview
            && self.facet == other.facet
    }
}

/// 按码点截断并加省略号。按字符不按字节——中文按字节切会切出半个字。
///
/// **只走到第 `limit + 1` 个字符就停。** 原先是先 `chars().count()` 数一遍再 `take`，
/// 于是「判断要不要截」这件事本身按正文长度收费——而单条 `result` 可以是几百 KB，
/// 首次订阅一个长对话要过上千条。
fn clip(raw: &str, limit: usize) -> String {
    let trimmed = raw.trim();
    match trimmed.char_indices().nth(limit) {
        None => trimmed.to_string(),
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
    }
}

/// 拿一个 JSON 值的文本形态，**是字符串就直接借，不拷**。
///
/// 原先一律 `to_string()`：一条几百 KB 的工具结果会被整份复制一遍，
/// 然后立刻截成 200 字扔掉。
fn as_text(value: &Value) -> Cow<'_, str> {
    match value.as_str() {
        Some(text) => Cow::Borrowed(text),
        None => Cow::Owned(value.to_string()),
    }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = value;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_str().filter(|s| !s.is_empty())
}

fn i64_at(value: &Value, path: &[&str]) -> Option<i64> {
    let mut cur = value;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.as_i64()
        .or_else(|| cur.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
}

/// 路径压成「短路径」：留最后两段。
///
/// 实测 `relativeWorkspacePath` 这个名字骗人，里面是**绝对路径**
///（`C:\lcc\workspace\cursor-box\src\gateway-shim\httpsHook.ts`）。整条铺出来会把
/// 那一行挤满，只留文件名又分不清同名文件，所以留两段：`gateway-shim/httpsHook.ts`。
fn short_path(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .split(['\\', '/'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    match parts.len() {
        0 => raw.trim().to_string(),
        1 => parts[0].to_string(),
        n => format!("{}/{}", parts[n - 2], parts[n - 1]),
    }
}

/// 只取首行，用来把命令输出收成一句。
fn first_line(raw: &str) -> &str {
    raw.trim().lines().next().unwrap_or("").trim_end()
}

/// 工具参数/结果的**对象形态**。
///
/// 实测 `params` 是一段 **JSON 文本**（不是对象），`rawArgs` 与部分 `result` 才是对象，
/// 还有一部分 `result` 是不以 `{` 开头的裸字符串。三种都要认。
///
/// 超过 [`ARGS_PARSE_LIMIT`] 的不解析：`edit_file_v2` 的参数里有 `streamingContent`
///（正在写入的整份文件内容），首次订阅一个长对话要过上千条，不设闸就是按正文长度收费。
/// 不解析时退回截断 JSON——比空着强。
fn as_object_ish(value: &Value) -> Option<Cow<'_, Value>> {
    match value {
        Value::Object(_) => Some(Cow::Borrowed(value)),
        Value::String(text) => {
            let head = text.trim_start();
            if !head.starts_with('{') || text.len() > ARGS_PARSE_LIMIT {
                return None;
            }
            serde_json::from_str(text).ok().map(Cow::Owned)
        }
        _ => None,
    }
}

/// 命令原文（已 trim）。截断由调用方按自己的档来。
fn term_command(args: &Value) -> Option<String> {
    str_at(args, &["command"])
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
}

/// 输出全文（已 trim）。展开体与「是否多行」用这个，不要用首行。
fn term_output_full(result: &Value) -> Option<String> {
    str_at(result, &["output"])
        .map(str::trim)
        .filter(|o| !o.is_empty())
        .map(str::to_string)
}

/// 输出首行，行内摘要用。
fn term_output(result: &Value) -> Option<String> {
    str_at(result, &["output"])
        .map(first_line)
        .filter(|l| !l.is_empty())
        .map(|l| clip(l, RESULT_LIMIT))
}

fn term_exit_code(result: &Value) -> Option<i64> {
    i64_at(result, &["exitCode"])
}

fn term_rejected(result: &Value) -> bool {
    result.get("rejected").and_then(Value::as_bool) == Some(true)
}

/// 读文件的行范围人话。没有范围就是 `None`。
fn read_range(args: &Value) -> Option<String> {
    match (i64_at(args, &["offset"]), i64_at(args, &["limit"])) {
        (Some(offset), Some(limit)) if limit > 0 => {
            Some(format!("第 {}–{} 行", offset + 1, offset + limit))
        }
        (Some(offset), _) if offset > 0 => Some(format!("从第 {} 行起", offset + 1)),
        _ => None,
    }
}

fn glob_hits(result: &Value) -> Option<i64> {
    let dirs = result.get("directories")?.as_array()?;
    Some(dirs.iter().filter_map(|d| i64_at(d, &["totalFiles"])).sum())
}

fn tool_args(tool: &Value) -> Option<Cow<'_, Value>> {
    tool.get("params")
        .filter(|v| !v.is_null())
        .or_else(|| tool.get("rawArgs"))
        .and_then(as_object_ish)
}

fn tool_result_obj(tool: &Value) -> Option<Cow<'_, Value>> {
    tool.get("result")
        .filter(|v| !v.is_null())
        .and_then(as_object_ish)
}

/// 参数那一半的人话。`None` = 这个工具没见过，交给调用方退回截断 JSON。
///
/// 字段名全部来自只读探针
///（`store::tests::what_do_the_tool_args_and_results_actually_look_like`），
/// 不是猜的：读文件是 `targetFile`，改/删文件是 `relativeWorkspacePath`，
/// 跑命令是 `command`，两种搜索分别是 `pattern` 与 `globPattern`。
///
/// `Some("")` 与 `None` 不是一回事：前者是「认得这个工具，但它没什么可摘要的」
///（比如 MCP 工具，名字本身已经说明一切），后者才是「不认识」。
///
/// **认得出的工具一律 `Some`，哪怕参数里一个字段都取不到。** 早先是用 `?` 一路
/// 短路，于是「认得这个工具、只是这条的参数是空的」和「没见过这个工具」返回同一个
/// `None`，双双退回 JSON 原文——真机上就长成 `修改 · {} → {}`（真库 328 条）和
/// `等待 · {"taskId":"","blockUntilMs":5000}`（518 条）。标签已经说了在干嘛，
/// 留白也比铺半份 JSON 强。
fn tool_head(name: &str, args: &Value) -> Option<String> {
    let text = match name {
        "read_file_v2" => read_head(args),
        "edit_file_v2" | "delete_file" => str_at(args, &["relativeWorkspacePath"])
            .map(short_path)
            .unwrap_or_default(),
        "run_terminal_command_v2" => term_command(args)
            .map(|c| clip(&c, PARAMS_LIMIT))
            .unwrap_or_default(),
        "ripgrep_raw_search" => pattern_head(args, "pattern", "path"),
        "glob_file_search" => pattern_head(args, "globPattern", "targetDirectory"),
        "read_lints" => lints_head(args),
        "todo_write" => count_head(args, "todos", "条待办"),
        "task_v2" => one_of(args, &["description", "name"], PARAMS_LIMIT),
        "ask_question" => match str_at(args, &["title"]) {
            Some(title) => clip(title, PARAMS_LIMIT),
            None => count_head(args, "questions", "个问题"),
        },
        "get_mcp_tools" => mcp_tools_head(args),
        "set_active_branch" => one_of(args, &["branchName"], PARAMS_LIMIT),
        "await" => one_of(args, &["taskId"], PARAMS_LIMIT),
        // 以下几个是这一轮真机自检翻出来的：原先没映射，于是整份参数 JSON 直接
        // 铺在过程行里。频次按真库（探针 `linger-r5/tools.py`）：
        // update_current_step 376 / web_search 106 / web_fetch 53 /
        // search_conversations 46 / generate_image 32 / create_plan 14 / switch_mode 8。
        "update_current_step" => one_of(args, &["currentStep"], PARAMS_LIMIT),
        "web_search" => one_of(args, &["searchTerm"], PARAMS_LIMIT),
        "web_fetch" => one_of(args, &["url"], PARAMS_LIMIT),
        "search_conversations" => one_of(args, &["query"], PARAMS_LIMIT),
        "generate_image" => one_of(args, &["description"], PARAMS_LIMIT),
        // 整份计划书就在参数里（实测单条上万字）。铺出来会把这一段过程整个挤没，
        // 而「写了个计划」这件事标签已经说了。
        "create_plan" => String::new(),
        "switch_mode" => match (str_at(args, &["fromModeId"]), str_at(args, &["toModeId"])) {
            (Some(from), Some(to)) => format!("{from} → {to}"),
            (_, Some(to)) => to.to_string(),
            _ => String::new(),
        },
        // MCP 工具的参数是 `{tools:[{name,parameters}]}`，而工具名本身
        //（`mcp-linger-wait_for_user_input`）已经把服务与工具都说清了，没什么可补的。
        _ if name.starts_with("mcp-") => String::new(),
        _ => return None,
    };
    Some(text)
}

/// 头几个键里第一个有内容的，截断后返回。取不到就空串。
fn one_of(args: &Value, keys: &[&str], limit: usize) -> String {
    keys.iter()
        .find_map(|k| str_at(args, &[k]))
        .map(|text| clip(text, limit))
        .unwrap_or_default()
}

/// `pattern · 短路径` 这一类。
fn pattern_head(args: &Value, pattern_key: &str, path_key: &str) -> String {
    let Some(pattern) = str_at(args, &[pattern_key]) else {
        return String::new();
    };
    let pattern = clip(pattern, PATTERN_LIMIT);
    match str_at(args, &[path_key]) {
        Some(path) => format!("{pattern} · {}", short_path(path)),
        None => pattern,
    }
}

/// 「N 条待办」这一类：数组长度。数组不在就空串（`{"merge":true}` 实测 228 条）。
fn count_head(args: &Value, key: &str, unit: &str) -> String {
    args.get(key)
        .and_then(Value::as_array)
        .map(|items| format!("{} {unit}", items.len()))
        .unwrap_or_default()
}

fn read_head(args: &Value) -> String {
    let Some(file) = str_at(args, &["targetFile"]).map(short_path) else {
        return String::new();
    };
    // offset 实测是 0 基，显示成人看的 1 基。
    match read_range(args) {
        Some(range) => format!("{file} · {range}"),
        None => file,
    }
}

fn lints_head(args: &Value) -> String {
    let Some(paths) = args.get("paths").and_then(Value::as_array) else {
        return String::new();
    };
    let Some(first) = paths.first().and_then(Value::as_str).map(short_path) else {
        return String::new();
    };
    match paths.len() {
        1 => first,
        n => format!("{first} 等 {n} 处"),
    }
}

fn mcp_tools_head(args: &Value) -> String {
    let server = str_at(args, &["server"]).unwrap_or("");
    let tool = str_at(args, &["toolName"]).unwrap_or("");
    match (server.is_empty(), tool.is_empty()) {
        (true, true) => str_at(args, &["pattern"]).unwrap_or("").to_string(),
        (false, false) => format!("{server} · {tool}"),
        (false, true) => server.to_string(),
        (true, false) => tool.to_string(),
    }
}

/// 结果那一半的人话。没什么值得说的就 `None`——一行里塞半份 JSON 才是噪音。
///
/// 键名同样来自探针：跑命令是 `output`/`exitCode`/`rejected`，
/// 读文件是 `totalLinesInFile`，查找文件是 `directories[].totalFiles`。
fn tool_tail(name: &str, result: &Value) -> Option<String> {
    match name {
        "run_terminal_command_v2" => {
            if term_rejected(result) {
                return Some("已拒绝执行".to_string());
            }
            let code = term_exit_code(result).filter(|c| *c != 0);
            let out = term_output(result);
            match (code, out) {
                (Some(code), Some(out)) => Some(format!("退出码 {code} · {out}")),
                (Some(code), None) => Some(format!("退出码 {code}")),
                (None, Some(out)) => Some(out),
                (None, None) => None,
            }
        }
        // 二进制文件读出来是 0 行，报「共 0 行」看着像读空了，不如不报。
        "read_file_v2" => i64_at(result, &["totalLinesInFile"])
            .filter(|n| *n > 0)
            .map(|n| format!("共 {n} 行")),
        "glob_file_search" => glob_hits(result).map(|total| format!("命中 {total} 个文件")),
        "ripgrep_raw_search" => {
            str_at(result, &["error"]).map(|e| format!("失败：{}", clip(e, RESULT_LIMIT)))
        }
        // 用户对「向用户提问」的回答**只存在这里**：实测 132 条 ask_question 里 19 条带回答，
        // 而这些回答没有一条同时以 `type=1` 用户气泡的形式存在（0/19）。所以既不能把这类
        // 工具当重复过滤掉，也不能只报个问题标题——那样用户自己说的话就丢了。
        "ask_question" => result
            .get("answers")
            .and_then(Value::as_array)
            .and_then(|answers| {
                answers
                    .iter()
                    .filter_map(|a| str_at(a, &["freeformText"]))
                    .map(str::trim)
                    .find(|t| !t.is_empty())
            })
            .map(|answer| format!("答：{}", clip(answer, RESULT_LIMIT))),
        _ => None,
    }
}

/// 工具那一行的细节：**按工具类型翻成人话**，跑完了再补一句结果摘要。
///
/// 原先是「截断的参数 JSON + `→` + 截断的结果 JSON」，对任何工具一视同仁，于是面板上
/// 是一堆 `{"command":"$env:LIB=''; …` 和 `C:\Users\Administrator\AppData\Local\…`。
/// 现在按名字分派（[`tool_head`] / [`tool_tail`]），认不出的工具**才**退回原来的形态——
/// 退回而不是留空：认不出的工具留白会被读成「这一步什么都没干」。
fn tool_detail(name: &str, tool: &Value) -> String {
    let args = tool
        .get("params")
        .filter(|v| !v.is_null())
        .or_else(|| tool.get("rawArgs"));
    let result = tool.get("result").filter(|v| !v.is_null());

    // 两档**整行一致**：要么参数与结果都是人话，要么都退回截断 JSON。
    // 混着来（参数是人话、结果是半份 JSON）比原来更难读。
    let Some(head) = args
        .and_then(as_object_ish)
        .and_then(|obj| tool_head(name, &obj))
    else {
        let raw = worth_showing(&clip(
            &args.map(as_text).unwrap_or(Cow::Borrowed("")),
            PARAMS_LIMIT,
        ));
        let tail = result
            .map(as_text)
            .map(|text| clip(&text, RESULT_LIMIT))
            .and_then(|text| worth_showing(&text));
        return join_detail(raw.unwrap_or_default(), tail);
    };

    let tail = result
        .and_then(as_object_ish)
        .and_then(|obj| tool_tail(name, &obj));
    join_detail(head, tail)
}

/// 空壳 JSON（`{}` / `[]` / `null`）当没有。
///
/// 退回 JSON 原文那条路是留给「没见过的工具」的，好歹能看出它收了什么参数；
/// 但参数本身就是个空壳时，铺出来的是字面量 `{}`——真机上那一行长成
/// `修改 · {} → {}`，既没有信息也没有留白。
fn worth_showing(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if matches!(trimmed, "" | "{}" | "[]" | "null") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 参数摘要与结果摘要拼成一行细节。结果单独一行、带 `→`，与原来的形态一致。
fn join_detail(head: String, tail: Option<String>) -> String {
    match (head.is_empty(), tail) {
        (_, None) => head,
        (true, Some(tail)) => tail,
        (false, Some(tail)) => format!("{head}\n→ {tail}"),
    }
}

/// 文件修改那一行的 `+N −M`。
///
/// **实测：Cursor 没有把这两个数存下来。** 拿整个气泡（含把 JSON 字符串就地解析后
/// 再往下走）扫一遍，键名带 add/remov/delet/line 且值是数字的路径全库只有
/// `precomputedDiff.lines[].modifiedLineNumber` 一条；`result` 解析后只有
/// `afterContentId`/`beforeContentId`。所以只能按逐行 diff 自己数
///（探针：`store::tests::where_do_edit_tools_keep_their_line_counts`）。
///
/// 两条边界写在这儿，免得以后有人以为是漏了：
///
/// - **只有约三成的文件修改气泡带这份 diff**（实测 5303 条里 1573 条）。
///   取不到就 `None`，前端不画徽标——少一个徽标不会被读成「这一步没干活」，
///   与「一步都解析不出来必须明说」不是一回事。
/// - **`removed` 没有真实样本**：取样 21 万行的 `type` 清一色 `added`（那批多是新建文件）。
///   两种拼写都认是防御性写法，不是实测结论。
fn edit_line_counts(tool: &Value) -> Option<(i64, i64)> {
    let lines = tool
        .get("additionalData")?
        .get("precomputedDiff")?
        .get("lines")?
        .as_array()?;
    let mut added = 0i64;
    let mut removed = 0i64;
    for line in lines {
        match line.get("type").and_then(Value::as_str) {
            Some("added") => added += 1,
            Some("removed") | Some("deleted") => removed += 1,
            _ => {}
        }
    }
    // 一行都没动就别画徽标：`+0 −0` 和「这个工具本来就不改文件」看着一样，纯噪音。
    if added == 0 && removed == 0 {
        return None;
    }
    Some((added, removed))
}

/// 第 `limit + 1` 个字符存在吗——「截断发生了没有」的判法，与 [`clip`] 同一走法，
/// 不整段数长度。
fn over_limit(text: &str, limit: usize) -> bool {
    text.trim().char_indices().nth(limit).is_some()
}

/// 逐行差异。空数组当没有——「有个空 diff」和「没有 diff」对用户是同一件事。
fn diff_lines(tool: &Value) -> Option<&Vec<Value>> {
    tool.get("additionalData")?
        .get("precomputedDiff")?
        .get("lines")?
        .as_array()
        .filter(|lines| !lines.is_empty())
}

/// 工具行点开还有没有东西。判据与 [`expanded_body`] 一一对应。
///
/// 只认两种：带逐行差异的（任何工具，按数据不按名字——与 [`edit_line_counts`]
/// 同一取舍），以及行内确实截掉了东西的终端命令（输出不止一行 / 输出超了
/// [`RESULT_LIMIT`] / 命令超了 [`PARAMS_LIMIT`]）。读文件、搜索这类一行就说完的，
/// 点开没有更多，不亮。
fn tool_expandable(name: &str, tool: &Value) -> bool {
    if diff_lines(tool).is_some() {
        return true;
    }
    if name != "run_terminal_command_v2" {
        return false;
    }
    let more_output = tool_result_obj(tool)
        .and_then(|obj| {
            term_output_full(&obj)
                .map(|out| out.lines().count() > 1 || over_limit(&out, RESULT_LIMIT))
        })
        .unwrap_or(false);
    if more_output {
        return true;
    }
    tool_args(tool)
        .and_then(|obj| term_command(&obj).map(|c| over_limit(&c, PARAMS_LIMIT)))
        .unwrap_or(false)
}

/// 点开一步之后看的那一份，按内容分形态。`None` = 这一步没有可展开的内容。
///
/// 只在用户点开时按单气泡取（`mirror_step_body`），所以走 [`BODY_TEXT_LIMIT`]
/// 这档大限，不挤 250ms 快照的预算。三种形态：
///
/// - `diff`：逐行差异（文件修改类，带 `precomputedDiff` 才有）；
/// - `term`：完整命令 + 输出（终端命令）;
/// - `think`：完整思考文本；
/// - `markdown`：`create_plan` 的计划书。过程行里不铺正文，悬停编辑器才取。
pub fn expanded_body(bubble: &Value) -> Option<Value> {
    let bubble_type = i64_at(bubble, &["type"])?;
    let capability = i64_at(bubble, &["capabilityType"]);
    match (bubble_type, capability) {
        (TYPE_ASSISTANT, Some(CAP_THINK)) => {
            let text = think_text(bubble)?;
            // 行内已完整显示的思考没有第二份可看——与 `expandable` 同一道门，
            // 双向一一对应：亮了必有体，有体必亮。
            if !over_limit(&text, THINK_LIMIT) {
                return None;
            }
            Some(json!({
                "kind": "think",
                "text": clip(&text, BODY_TEXT_LIMIT),
                "truncated": over_limit(&text, BODY_TEXT_LIMIT),
            }))
        }
        (TYPE_ASSISTANT, Some(CAP_TOOL)) => {
            let tool = bubble.get("toolFormerData")?;
            if let Some(lines) = diff_lines(tool) {
                return Some(diff_body(lines));
            }
            let name = str_at(tool, &["name"]).unwrap_or("");
            if name == "create_plan" {
                if let Some(body) = plan_body(tool) {
                    return Some(body);
                }
            }
            if name == "run_terminal_command_v2" && tool_expandable(name, tool) {
                return term_body(tool);
            }
            None
        }
        _ => None,
    }
}

/// 订阅内存里留下的思考全文 → 展开体。行内已经完整显示的不给第二份。
pub fn expanded_think_from_step(step: &Step) -> Option<Value> {
    if step.kind != StepKind::Think {
        return None;
    }
    let text = step.think_full_text();
    if text.trim().is_empty() || !over_limit(text, THINK_LIMIT) {
        return None;
    }
    Some(json!({
        "kind": "think",
        "text": clip(text, BODY_TEXT_LIMIT),
        "truncated": over_limit(text, BODY_TEXT_LIMIT),
    }))
}

/// 逐行差异的展开体。`t` 是 `+` / `-` / 空格（实测取值清一色 `added`，
/// `removed`/`deleted` 按防御写——见 [`edit_line_counts`] 的边界说明）。
/// 旧片段和新片段合成逐行差异，给 Grok 的 `search_replace` / `content: diff` 用。
///
/// 先对齐两边相同的头尾，只展开中间那截。中间太大就整段先删后加，避免对整文件做平方比较。
pub fn diff_preview(old: &str, new: &str) -> Value {
    let old_lines = split_preview_lines(old);
    let new_lines = split_preview_lines(new);
    let mut rows: Vec<Value> = Vec::new();
    push_line_diff(&old_lines, &new_lines, &mut rows);
    let total = rows.len();
    if rows.len() > DIFF_LINES_LIMIT {
        rows.truncate(DIFF_LINES_LIMIT);
    }
    json!({
        "kind": "diff",
        "lines": rows,
        "total": total,
        "truncated": total > DIFF_LINES_LIMIT,
    })
}

fn split_preview_lines(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = text.split('\n').map(|line| line.to_string()).collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.len() > 4_000 {
        lines.truncate(4_000);
    }
    lines
}

fn push_line_diff(old: &[String], new: &[String], out: &mut Vec<Value>) {
    let mut pre = 0usize;
    while pre < old.len() && pre < new.len() && old[pre] == new[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf + pre < old.len()
        && suf + pre < new.len()
        && old[old.len() - 1 - suf] == new[new.len() - 1 - suf]
    {
        suf += 1;
    }
    let old_mid = &old[pre..old.len() - suf];
    let new_mid = &new[pre..new.len() - suf];
    let ctx = 2usize;
    let pre_from = pre.saturating_sub(ctx);
    for (offset, line) in old[pre_from..pre].iter().enumerate() {
        out.push(diff_row(" ", (pre_from + offset + 1) as i64, line));
    }
    if old_mid.len() * new_mid.len() > 160 * 160 {
        for (i, line) in old_mid.iter().enumerate() {
            out.push(diff_row("-", (pre + i + 1) as i64, line));
        }
        for (i, line) in new_mid.iter().enumerate() {
            out.push(diff_row("+", (pre + i + 1) as i64, line));
        }
    } else {
        push_lcs_diff(old_mid, new_mid, pre, out);
    }
    let suf_old = &old[old.len() - suf..];
    let suf_take = suf_old.len().min(ctx);
    let new_line0 = pre + new_mid.len();
    for (offset, line) in suf_old.iter().take(suf_take).enumerate() {
        out.push(diff_row(" ", (new_line0 + offset + 1) as i64, line));
    }
}

fn push_lcs_diff(old: &[String], new: &[String], old_base: usize, out: &mut Vec<Value>) {
    let n = old.len();
    let m = new.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if old[i] == new[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut i = 0usize;
    let mut j = 0usize;
    let mut old_no = old_base;
    let mut new_no = old_base;
    while i < n && j < m {
        if old[i] == new[j] {
            old_no += 1;
            new_no += 1;
            out.push(diff_row(" ", new_no as i64, &old[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            old_no += 1;
            out.push(diff_row("-", old_no as i64, &old[i]));
            i += 1;
        } else {
            new_no += 1;
            out.push(diff_row("+", new_no as i64, &new[j]));
            j += 1;
        }
    }
    while i < n {
        old_no += 1;
        out.push(diff_row("-", old_no as i64, &old[i]));
        i += 1;
    }
    while j < m {
        new_no += 1;
        out.push(diff_row("+", new_no as i64, &new[j]));
        j += 1;
    }
}

fn diff_row(sign: &str, line_no: i64, text: &str) -> Value {
    json!({
        "t": sign,
        "n": line_no,
        "s": clip_line(text.trim_end_matches('\r'), DIFF_LINE_LIMIT),
    })
}

fn preview_line_counts(preview: Option<&Value>) -> (Option<i64>, Option<i64>) {
    let Some(lines) = preview
        .and_then(|body| body.get("lines"))
        .and_then(Value::as_array)
    else {
        return (None, None);
    };
    let mut added = 0i64;
    let mut removed = 0i64;
    for line in lines {
        match line.get("t").and_then(Value::as_str) {
            Some("+") => added += 1,
            Some("-") => removed += 1,
            _ => {}
        }
    }
    if added == 0 && removed == 0 {
        (None, None)
    } else {
        (Some(added), Some(removed))
    }
}

const PLAN_BODY_LIMIT: usize = 80_000;

/// 计划书在参数 `plan`（字符串或 `{content}`）里。过程行继续留空，这里只给悬停编辑器。
fn plan_body(tool: &Value) -> Option<Value> {
    let args = tool_args(tool)?;
    let text = str_at(&args, &["plan"])
        .map(ToString::to_string)
        .or_else(|| str_at(&args, &["plan", "content"]).map(ToString::to_string))
        .or_else(|| str_at(&args, &["overview"]).map(ToString::to_string))
        .unwrap_or_default();
    if text.trim().is_empty() {
        return None;
    }
    let title = str_at(&args, &["name"]).unwrap_or("计划");
    Some(json!({
        "kind": "markdown",
        "title": clip(title, 120),
        "text": clip(&text, PLAN_BODY_LIMIT),
        "truncated": over_limit(&text, PLAN_BODY_LIMIT),
    }))
}

fn diff_body(lines: &[Value]) -> Value {
    let shown: Vec<Value> = lines
        .iter()
        .take(DIFF_LINES_LIMIT)
        .map(|line| {
            let t = match line.get("type").and_then(Value::as_str) {
                Some("added") => "+",
                Some("removed") | Some("deleted") => "-",
                _ => " ",
            };
            let content = line.get("content").and_then(Value::as_str).unwrap_or("");
            json!({
                "t": t,
                "n": i64_at(line, &["modifiedLineNumber"]),
                "s": clip_line(content.trim_end_matches('\r'), DIFF_LINE_LIMIT),
            })
        })
        .collect();
    json!({
        "kind": "diff",
        "lines": shown,
        "total": lines.len(),
        "truncated": lines.len() > DIFF_LINES_LIMIT,
    })
}

/// 差异行的截断：**不 trim**——行首缩进是代码的一部分，剪掉就读不出层级了。
fn clip_line(raw: &str, limit: usize) -> String {
    match raw.char_indices().nth(limit) {
        None => raw.to_string(),
        Some((cut, _)) => format!("{}…", &raw[..cut]),
    }
}

/// 终端步的展开体：完整命令 + 输出。两样都没有就不给（与 [`tool_expandable`] 对应：
/// 那边亮点的前提就是至少截掉过一样东西）。
fn term_body(tool: &Value) -> Option<Value> {
    let args = tool_args(tool);
    let command = args.as_ref().and_then(|args|term_command(args));
    let result = tool_result_obj(tool);
    let output = result.as_deref().and_then(term_output_full);
    if command.is_none() && output.is_none() {
        return None;
    }
    let out_full = output.unwrap_or_default();
    Some(json!({
        "kind": "term",
        "shell": args.as_ref().and_then(|args|str_at(args,&["shell"])),
        "command": clip(command.as_deref().unwrap_or(""), BODY_TEXT_LIMIT),
        "output": clip(&out_full, BODY_TEXT_LIMIT),
        "exitCode": result.as_deref().and_then(term_exit_code),
        "truncated": over_limit(&out_full, BODY_TEXT_LIMIT),
    }))
}

/// 按工具类型给出结构化摘要。认不出 / 解析不了 / 关键字段都空 → `None`。
fn tool_facet(name: &str, tool: &Value) -> Option<Value> {
    let args = tool_args(tool)?;
    match name {
        "run_terminal_command_v2" => {
            let command = term_command(&args)
                .map(|c| clip(&c, PARAMS_LIMIT))
                .unwrap_or_default();
            let result = tool_result_obj(tool);
            let (output, exit_code, rejected) = match result.as_deref() {
                Some(obj) => (
                    term_output(obj).unwrap_or_default(),
                    term_exit_code(obj),
                    term_rejected(obj),
                ),
                None => (String::new(), None, false),
            };
            if command.is_empty() && output.is_empty() && !rejected {
                return None;
            }
            Some(json!({
                "type": "term",
                "shell": str_at(&args,&["shell"]),
                "command": command,
                "output": output,
                "exitCode": exit_code,
                "rejected": rejected,
            }))
        }
        "read_file_v2" => {
            let raw = str_at(&args, &["targetFile"])?;
            let path = short_path(raw);
            if path.is_empty() {
                return None;
            }
            let total = tool_result_obj(tool)
                .and_then(|obj| i64_at(&obj, &["totalLinesInFile"]))
                .filter(|n| *n > 0);
            Some(json!({
                "type": "file",
                "op": "read",
                "path": path,
                "fullPath": raw,
                "range": read_range(&args),
                "totalLines": total,
            }))
        }
        "edit_file_v2" | "delete_file" => {
            let raw = str_at(&args, &["relativeWorkspacePath"])?;
            let path = short_path(raw);
            if path.is_empty() {
                return None;
            }
            Some(json!({
                "type": "file",
                "op": if name == "edit_file_v2" { "edit" } else { "delete" },
                "path": path,
                "fullPath": raw,
                "range": Value::Null,
                "totalLines": Value::Null,
            }))
        }
        "ripgrep_raw_search" => {
            let pattern = str_at(&args, &["pattern"]).map(|p| clip(p, PATTERN_LIMIT))?;
            if pattern.is_empty() {
                return None;
            }
            let error = tool_result_obj(tool)
                .and_then(|obj| str_at(&obj, &["error"]).map(|e| clip(e, RESULT_LIMIT)));
            Some(json!({
                "type": "search",
                "op": "grep",
                "pattern": pattern,
                "scope": str_at(&args, &["path"]).map(short_path),
                "hits": Value::Null,
                "error": error,
            }))
        }
        "glob_file_search" => {
            let pattern = str_at(&args, &["globPattern"]).map(|p| clip(p, PATTERN_LIMIT))?;
            if pattern.is_empty() {
                return None;
            }
            Some(json!({
                "type": "search",
                "op": "glob",
                "pattern": pattern,
                "scope": str_at(&args, &["targetDirectory"]).map(short_path),
                "hits": tool_result_obj(tool).and_then(|obj| glob_hits(&obj)),
                "error": Value::Null,
            }))
        }
        "read_lints" => {
            let paths = args.get("paths")?.as_array()?;
            let raw = paths.first().and_then(Value::as_str)?;
            let path = short_path(raw);
            if path.is_empty() {
                return None;
            }
            let extra = if paths.len() > 1 {
                Some(paths.len() as i64)
            } else {
                None
            };
            Some(json!({
                "type": "file",
                "op": "lint",
                "path": path,
                "fullPath": raw,
                "range": Value::Null,
                "totalLines": Value::Null,
                "extra": extra,
            }))
        }
        _ => None,
    }
}

/// `README.md` 这种没有斜杠的相对路径也是文件。纯单词（`cargo`）不是。
fn looks_like_file_path(arg: &str) -> bool {
    let arg = arg.trim().trim_matches('`').trim().trim_matches('"').trim();
    if arg.is_empty() || arg.contains('\n') || arg.contains('\r') {
        return false;
    }
    arg.contains('\\') || arg.contains('/') || arg.contains('.')
}

/// 补丁内存流只有一根 `arg` 和一根 `toolResult`，没有结构化 params。
fn stream_tool_facet(name: &str, arg: &str, tool_result: &str) -> Option<Value> {
    // [linger-mirror-ui-20260930] parse Grok tool titles into name+arg
    match name {
        "run_terminal_command_v2" | "run_command" | "Execute" | "Shell" | "Bash" | "execute" | "shell" | "bash" => {
            let command = arg.trim();
            let command = if command.is_empty() {
                String::new()
            } else {
                clip(command, PARAMS_LIMIT)
            };
            let peek = first_line(tool_result);
            let output = if peek.is_empty() {
                String::new()
            } else {
                clip(peek, RESULT_LIMIT)
            };
            if command.is_empty() && output.is_empty() {
                return None;
            }
            Some(json!({
                "type": "term",
                "command": command,
                "output": output,
                "exitCode": Value::Null,
                "rejected": false,
            }))
        }
        "read_file_v2" | "edit_file_v2" | "delete_file" | "read_lints" | "read_file"
        | "write_file" | "edit_file" | "Read" | "Write" | "Edit" | "Delete" | "read" | "write"
        | "edit" | "delete" => {
            if !looks_like_file_path(arg) {
                return None;
            }
            let path = short_path(arg);
            if path.is_empty() {
                return None;
            }
            let op = match name.to_ascii_lowercase().as_str() {
                "read_file_v2" | "read_file" | "read" => "read",
                "edit_file_v2" | "edit_file" | "edit" => "edit",
                "write_file" | "write" => "write",
                "read_lints" => "lint",
                _ => "delete",
            };
            Some(json!({
                "type": "file",
                "op": op,
                "path": path,
                "fullPath": arg.trim(),
                "range": Value::Null,
                "totalLines": Value::Null,
            }))
        }
        "ripgrep_raw_search" | "glob_file_search" => {
            let pattern = arg.trim();
            if pattern.is_empty() {
                return None;
            }
            Some(json!({
                "type": "search",
                "op": if name == "ripgrep_raw_search" { "grep" } else { "glob" },
                "pattern": clip(pattern, PATTERN_LIMIT),
                "scope": Value::Null,
                "hits": Value::Null,
                "error": Value::Null,
            }))
        }
        _ => None,
    }
}

/// 把一个气泡翻成一步。认不出来返回 `None`，由调用方记进 [`Digest::unknown`]。
pub fn step_from_bubble(bubble_id: &str, bubble: &Value) -> Option<Step> {
    let created_at = str_at(bubble, &["createdAt"])
        .unwrap_or_default()
        .to_string();
    let bubble_type = i64_at(bubble, &["type"])?;
    let capability = i64_at(bubble, &["capabilityType"]);

    let base = |kind: StepKind, label: &str, detail: String| Step {
        bubble_id: bubble_id.to_string(),
        kind,
        label: label.to_string(),
        detail,
        status: None,
        duration_ms: None,
        added: None,
        removed: None,
        expandable: false,
        full_detail: None,
        preview: None,
        created_at: created_at.clone(),
        live: false,
        facet: None,
    };

    match (bubble_type, capability) {
        (TYPE_USER, _) => {
            let text = str_at(bubble, &["text"])
                .or_else(|| str_at(bubble, &["richText"]))
                .unwrap_or_default();
            let said = user_text(text)?;
            Some(base(StepKind::User, "你", clip(&said, USER_TEXT_LIMIT)))
        }
        // 没正文的思考气泡整条丢掉，理由见 [`think_text`]。丢掉≠未识别：
        // `is_ignorable` 那边同一个判据，不会污染漂移信号。
        (TYPE_ASSISTANT, Some(CAP_THINK)) => {
            let text = think_text(bubble)?;
            Some(think_step(
                base(StepKind::Think, "思考", String::new()),
                &text,
                i64_at(bubble, &["thinkingDurationMs"]),
            ))
        }
        (TYPE_ASSISTANT, Some(CAP_TOOL)) => {
            let tool = bubble.get("toolFormerData")?;
            let name = str_at(tool, &["name"]).unwrap_or("工具");
            let (added, removed) = match edit_line_counts(tool) {
                Some((a, r)) => (Some(a), Some(r)),
                None => (None, None),
            };
            Some(Step {
                added,
                removed,
                expandable: tool_expandable(name, tool),
                // 实测进行中是 `status: "loading"`，取样里没见过缺 status 的工具气泡；
                // 真缺了也当还在跑，判成未知会让**进行中的那一步从界面上消失**，
                // 而那恰恰是最该看见的一步。
                status: Some(str_at(tool, &["status"]).unwrap_or("running").to_string()),
                facet: tool_facet(name, tool),
                // label 保留**工具原名**：前端按 `label.includes("wait_for_user_input")`
                // 滤掉「等待用户输入」那一步（它就是聊天气泡本身）。翻成人话就滤不掉了，
                // 每个回合会多出一行噪音。人话全在 detail 里。
                ..base(StepKind::Tool, name, tool_detail(name, tool))
            })
        }
        (TYPE_ASSISTANT, None) => {
            let text = str_at(bubble, &["text"])?;
            Some(Step {
                // 回合耗时。Cursor 界面上 `Worked for 1m 7s` 就是这个数，落在回合
                // **最后**那条正文气泡上（实测 181 条里 172 条是这个形状）。
                //
                // 不自己按 `createdAt` 跨度算：Cursor 把一批工具气泡在同一次刷盘里
                // 一起写下，`createdAt` 记的是落盘时刻，段内跨度实测 44 段里 40 段
                // 不到 1 秒——算出来永远是 0。也不用 `additionalData.startedAtMs`：
                // 只有 `run_terminal_command_v2` 有，覆盖率 6.7%。
                duration_ms: i64_at(bubble, &["turnDurationMs"]),
                ..base(StepKind::Text, "回复", clip(&crate::artifacts::enrich(text), REPLY_TEXT_LIMIT))
            })
        }
        // 认得出是助手气泡，但 capabilityType 是没见过的值——这是升级漂移的信号。
        _ => None,
    }
}

/// 思考气泡里那段推理文本。**空的就当没有。**
///
/// 先读 `thinking.text`；空了再拼 `allThinkingBlocks`（与补丁 `__lingerExtractThinking`
/// 同一条路）。真库探针里大量气泡两处都空——那些仍当占位，不画空行。
fn think_text(bubble: &Value) -> Option<Cow<'_, str>> {
    if let Some(text) = str_at(bubble, &["thinking", "text"]).filter(|text| !text.trim().is_empty())
    {
        return Some(Cow::Borrowed(text));
    }
    let blocks = bubble.get("allThinkingBlocks")?.as_array()?;
    let mut parts: Vec<&str> = Vec::new();
    for block in blocks {
        let piece = block
            .get("text")
            .and_then(Value::as_str)
            .or_else(|| block.as_str())
            .unwrap_or("");
        if !piece.trim().is_empty() {
            parts.push(piece);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(Cow::Owned(parts.join("\n\n")))
    }
}

/// 行内截 `THINK_LIMIT`，超了的全文（顶到 `BODY_TEXT_LIMIT`）另放 `full_detail`。
fn think_step(mut step: Step, raw: &str, duration_ms: Option<i64>) -> Step {
    let expandable = over_limit(raw, THINK_LIMIT);
    step.kind = StepKind::Think;
    step.label = "思考".to_string();
    step.detail = clip(raw, THINK_LIMIT);
    step.duration_ms = duration_ms;
    step.expandable = expandable;
    step.full_detail = expandable.then(|| clip(raw, BODY_TEXT_LIMIT));
    step
}

impl Step {
    /// 点开思考时优先用未截断的那份。
    pub fn think_full_text(&self) -> &str {
        self.full_detail
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(self.detail.as_str())
    }

    /// 两边都是思考且 `other` 更长时，留下更长的稿。时长 / 落定态不动。
    pub fn keep_longer_think(&mut self, other: &Step) -> bool {
        if self.kind != StepKind::Think || other.kind != StepKind::Think {
            return false;
        }
        let mine = self.think_full_text().chars().count();
        let theirs = other.think_full_text().chars().count();
        if theirs <= mine {
            return false;
        }
        self.detail = other.detail.clone();
        self.full_detail = other.full_detail.clone();
        self.expandable = other.expandable || over_limit(self.think_full_text(), THINK_LIMIT);
        true
    }
}

/// 用户气泡里**真人敲的**那部分。全是脚手架就返回 `None`。
///
/// 后台任务跑完时 Cursor 会替用户发一条回合触发消息，形状固定：一个
/// `<timestamp>` 块、一个 `<system_notification>` 块，再加一段模板 `<user_query>`
///（全库只有 "Briefly inform the user…" 和 "Perform any necessary follow-up
/// actions…" 两种英文模板）。Cursor 自己的界面上这些回合看不到用户消息——那本来
/// 就不是用户说的话。原样铺出来就是右侧一堵几百字的 XML 墙。
///
/// 判据是**剥完还剩什么**，不是「见到 `<system_notification>` 就丢」：真库 290 条
/// 里三块之外剩余文本为空的是 290 条（探针 `linger-r5/notif.py`），所以剥空即可判定；
/// 万一哪天用户真的在后台任务播报旁边自己敲了一句，剩余非空，那句照常留下。
///
/// 只对**开头就是脚手架**的正文动手：8 月真库全是 `<timestamp>` 开头；2026-09-08 对着
/// Cursor 3.18.9 又见到不带时间戳、直接 `<system_notification>` 开头的播报（对话
/// `8c668752` 10:13 那条），所以两种开头都认。用户正文里凑巧提到这些词不受影响。
pub(crate) fn user_text(raw: &str) -> Option<String> {
    let head = raw.trim_start();
    if !head.starts_with("<timestamp>") && !head.starts_with("<system_notification>") {
        return Some(raw.to_string());
    }
    let mut rest = String::with_capacity(raw.len());
    let mut cursor = raw;
    'outer: loop {
        for (open, close) in [
            ("<timestamp>", "</timestamp>"),
            ("<system_notification>", "</system_notification>"),
            ("<user_query>", "</user_query>"),
        ] {
            if let Some(at) = cursor.find(open) {
                // 开标签**之前**的文字是用户自己的，得留下。
                let (before, tail) = cursor.split_at(at);
                rest.push_str(before);
                match tail[open.len()..].find(close) {
                    Some(end) => {
                        cursor = &tail[open.len() + end + close.len()..];
                        continue 'outer;
                    }
                    // 开了没关：后面整段都算脚手架，别把半截 XML 铺出去。
                    None => break 'outer,
                }
            }
        }
        rest.push_str(cursor);
        break;
    }
    let kept = rest.trim();
    if kept.is_empty() {
        None
    } else {
        Some(kept.to_string())
    }
}

/// Cursor 后台任务收尾注入的伪用户句（含现场瘦形态：只有 timestamp + user_query）。
pub(crate) fn is_cursor_task_scaffold(raw: &str) -> bool {
    let head = raw.trim_start();
    if !head.starts_with("<timestamp>") && !head.starts_with("<system_notification>") {
        return false;
    }
    user_text(raw).is_none()
}

/// 一条真人敲的用户气泡：`(正文, createdAt)`。不是用户气泡、或剥掉脚手架后没剩下话 → `None`。
///
/// 给「从 Cursor 库把提问补回会话」用，所以要的是**完整**正文，不像 [`step_from_bubble`]
/// 那样按显示上限裁掉。只认 `text`，不回退 `richText`：那是 Lexical 编辑器的状态 JSON，
/// 不是可显示的文本，补进聊天气泡就是一堵花括号墙。`createdAt` 缺了给空串，由调用方决定
/// 怎么排（`digest` 的排序也是空串在前）。
pub(crate) fn user_question(bubble: &Value) -> Option<(String, String)> {
    if i64_at(bubble, &["type"]) != Some(TYPE_USER) {
        return None;
    }
    let said = user_text(str_at(bubble, &["text"])?)?;
    let created_at = str_at(bubble, &["createdAt"])
        .unwrap_or_default()
        .to_string();
    Some((said, created_at))
}

/// Cursor 用户气泡上的附图。权威是 `context.selectedImages`；对话流补丁会把同一组
/// 放在气泡顶层 `selectedImages`；顶层 `images` 常常只有 uuid、没有 path，仅作兜底。
/// 每条必须有非空 `path`，否则丢掉（读盘在 [`crate::wait::load_cursor_image`]）。
pub(crate) fn user_images(bubble: &Value) -> Vec<Value> {
    let from_context = bubble
        .get("context")
        .and_then(|ctx| ctx.get("selectedImages"))
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty());
    let from_top = bubble
        .get("selectedImages")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty());
    let from_legacy = bubble.get("images").and_then(Value::as_array);
    let items = from_context
        .or(from_top)
        .or(from_legacy)
        .map_or(&[] as &[Value], |v| v);
    items
        .iter()
        .filter(|item| {
            item.get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| !path.trim().is_empty())
        })
        .cloned()
        .collect()
}

/// 认得出、且**永远不会有内容**的气泡：后台任务播报那种「用户消息」壳。
///
/// 认得出，只是没有人话可显示（见 [`user_text`]）。它**不是**漂移证据：算进 `unknown`
/// 的话，每个对话都会天然攒下一堆「未识别」，而 `unknown` 存在的唯一意义是
/// 「Cursor 是不是升级了」，掺了噪音这个信号就废了。
fn is_scaffold(bubble: &Value) -> bool {
    match i64_at(bubble, &["type"]) {
        Some(TYPE_USER) => {
            let text = str_at(bubble, &["text"])
                .or_else(|| str_at(bubble, &["richText"]))
                .unwrap_or_default();
            user_text(text).is_none()
        }
        _ => false,
    }
}

/// 认得出形状、但**此刻还是空壳**的助手气泡：没正文的正文气泡、没文字的思考气泡。
///
/// 8 月的结论是「思考与正文一次写定」，2026-09-07 对着 Cursor 3.18.9 重测推翻了它
/// （探针 `%TEMP%\linger-mirror-probe\timeline.py`）：正文气泡在**创建那一刻**就以
/// `text: ""` 落库，5.7 s 后的下一次刷盘才填上 69 个字；思考气泡同样先落空壳再回写。
/// 所以这类气泡**会变**，不能像脚手架那样丢掉——丢掉并记进 `seen` 就是永远不再读，
/// live 视图里回合中间的助手正文整段缺失，重开会话才出现。它们进 [`Digest::pending`]，
/// 由运行时按拍重读；真库里也确有永远空着的收尾占位气泡，等多久放弃由运行时定。
fn is_placeholder(bubble: &Value) -> bool {
    match i64_at(bubble, &["type"]) {
        Some(TYPE_ASSISTANT) => match i64_at(bubble, &["capabilityType"]) {
            None => str_at(bubble, &["text"]).is_none(),
            Some(CAP_THINK) => think_text(bubble).is_none(),
            _ => false,
        },
        _ => false,
    }
}

/// 一次解析的结果，含「有多少没认出来」与「哪些还是空壳」。
#[derive(Debug, Clone, Default)]
pub struct Digest {
    pub steps: Vec<Step>,
    /// `type/capabilityType` → 个数。
    pub unknown: BTreeMap<String, usize>,
    /// 认得出、但此刻还是空壳的助手气泡 id，按输入顺序。见 [`is_placeholder`]。
    pub pending: Vec<String>,
}

/// 解析一批气泡并按时间排序。
///
/// 排序用气泡自己的 `createdAt`（ISO-8601，字典序即时间序），**不用
/// `composerData.fullConversationHeadersOnly`**：那份顺序在 `composerData` 里，
/// 而实测 `composerData` 的刷盘比气泡落后约 80 分钟，拿它排序等于永远看不到最新几步。
pub fn digest(bubbles: &[(String, Value)]) -> Digest {
    let mut out = Digest::default();
    for (id, bubble) in bubbles {
        match step_from_bubble(id, bubble) {
            Some(step) => out.steps.push(step),
            // 空壳先于脚手架判：两者互斥（一个看助手、一个看用户），顺序只影响可读性。
            None if is_placeholder(bubble) => out.pending.push(id.clone()),
            None if is_scaffold(bubble) => {}
            None => {
                let key = format!(
                    "type={} capabilityType={}",
                    i64_at(bubble, &["type"])
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "?".into()),
                    i64_at(bubble, &["capabilityType"])
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                );
                *out.unknown.entry(key).or_insert(0) += 1;
            }
        }
    }
    out.steps.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then(a.bubble_id.cmp(&b.bubble_id))
    });
    out
}

/// 气泡 `createdAt`（`2026-09-06T10:05:18.348Z`）→ Unix 毫秒。
///
/// 只认 Cursor 实际写出的这一种形状：UTC、`Z` 结尾、秒后可带任意位小数。要拿它跟
/// `composerData.lastUpdatedAt`（毫秒数）比先后，字典序比不了，得换到同一把尺上。
/// 认不出就 `None`，调用方按「不知道」处理——这个值只用来判「工具是不是死在中止之前」，
/// 宁可漏判也不能把没解析出来的当成 0 去比。std 实现（days-from-civil），不为此加日期 crate。
pub fn iso_utc_to_ms(text: &str) -> Option<i64> {
    let text = text.trim().strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, fraction) = match time.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (time, None),
    };
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next()?.parse().ok()?;
    let second: i64 = clock_parts.next()?.parse().ok()?;
    if clock_parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let millis: i64 = match fraction {
        None => 0,
        Some(fraction) => {
            if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // 取前三位，不足补零：`.3` 是 300 ms，`.348271` 是 348 ms。
            let mut digits: String = fraction.chars().take(3).collect();
            while digits.len() < 3 {
                digits.push('0');
            }
            digits.parse().ok()?
        }
    };
    // Howard Hinnant 的 days_from_civil：公历日期 → 距 1970-01-01 的天数。
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1_000 + millis)
}

/// Unix 毫秒 → Cursor 那种 `2026-09-06T10:05:18.348Z`。内存流帧只有 `ts`，没有 `createdAt`。
/// 与 [`iso_utc_to_ms`] 互逆（毫秒精度）。
pub fn ms_to_iso_utc(ms: i64) -> String {
    let ms = ms.max(0);
    let millis = ms % 1000;
    let secs = ms / 1000;
    let second = secs % 60;
    let minutes = secs / 60;
    let minute = minutes % 60;
    let hours = minutes / 60;
    let hour = hours % 24;
    let days = hours / 24;
    // Howard Hinnant `civil_from_days`：距 1970-01-01 的天数 → 公历。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let mut month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    if month > 12 {
        month -= 12;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn stream_type(bubble: &Value) -> Option<i64> {
    match bubble.get("type") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

fn stream_text(bubble: &Value, key: &str) -> String {
    bubble
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// 补丁 Route B 一帧里的一条气泡 → 一步。形状见 `cursor-patch.ps1` 的 `getConversation`：
/// `{bubbleId, type, text, thinking, tool:{name,status,arg}, toolResult}`。
/// `capabilityType` 在透传时丢了，kind 只能按内容推断；推错由库版本兜底定稿。
pub fn step_from_stream(bubble: &Value, frame_at: &str) -> Option<Step> {
    let bubble_id = bubble.get("bubbleId")?.as_str()?.trim();
    if bubble_id.is_empty() {
        return None;
    }
    let text = stream_text(bubble, "text");
    let thinking = stream_text(bubble, "thinking");
    let tool = bubble.get("tool").filter(|v| !v.is_null());
    let tool_result = stream_text(bubble, "toolResult");
    let created_at = bubble
        .get("createdAt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(frame_at);

    let base = |kind: StepKind, label: &str, detail: String| Step {
        bubble_id: bubble_id.to_string(),
        kind,
        label: label.to_string(),
        detail,
        status: None,
        duration_ms: None,
        added: None,
        removed: None,
        expandable: false,
        full_detail: None,
        preview: None,
        created_at: created_at.to_string(),
        live: bubble.get("live").and_then(Value::as_bool).unwrap_or(true),
        facet: None,
    };

    if stream_type(bubble) == Some(TYPE_USER) {
        let said = user_text(&text)?;
        return Some(base(StepKind::User, "你", clip(&said, USER_TEXT_LIMIT)));
    }
    if let Some(tool) = tool {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("工具");
        let status = tool
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("running")
            .to_string();
        let arg = tool.get("arg").and_then(Value::as_str).unwrap_or("");
        let display = tool
            .get("display")
            .filter(|d| matches!(d["type"].as_str(), Some("chatgpt" | "antigravity")));
        let head = if arg.trim().is_empty() {
            String::new()
        } else if display.is_some() {
            clip(arg, PARAMS_LIMIT)
        } else if arg.contains('\\') || arg.contains('/') {
            short_path(arg)
        } else {
            clip(arg, PARAMS_LIMIT)
        };
        let tail = first_line(&tool_result);
        let detail = if tail.is_empty() {
            head
        } else if head.is_empty() {
            clip(tail, RESULT_LIMIT)
        } else {
            format!("{head}\n→ {}", clip(tail, RESULT_LIMIT))
        };
        let settled = matches!(
            status.as_str(),
            STATUS_COMPLETED | STATUS_ERROR | STATUS_CANCELLED
        );
        let preview = tool
            .get("preview")
            .cloned()
            .filter(|body| matches!(body.get("kind").and_then(Value::as_str), Some("diff" | "term" | "markdown")));
        let mut facet = display
            .cloned()
            .or_else(|| stream_tool_facet(name, arg, &tool_result));
        if preview.is_some() {
            if let Some(facet) = facet.as_mut() {
                facet["bodyKind"] = preview.as_ref().unwrap()["kind"].clone();
            }
        }
        let (added, removed) = preview_line_counts(preview.as_ref());
        return Some(Step {
            status: Some(status),
            live: !settled,
            added,
            removed,
            expandable: preview.is_some()
                || over_limit(&tool_result, RESULT_LIMIT)
                || over_limit(arg, PARAMS_LIMIT),
            preview,
            facet,
            ..base(StepKind::Tool, name, detail)
        });
    }
    if !thinking.trim().is_empty() && text.trim().is_empty() {
        // Grok 没有库版本来补时长：气泡自己带 `thinkingDurationMs` 才落定。
        // 0 在前端是 falsy，会一直转，所以只认正数。
        let duration_ms = bubble
            .get("thinkingDurationMs")
            .and_then(Value::as_i64)
            .filter(|ms| *ms > 0);
        let mut step = think_step(
            base(StepKind::Think, "思考", String::new()),
            &thinking,
            duration_ms,
        );
        step.live = bubble
            .get("live")
            .and_then(Value::as_bool)
            .unwrap_or(duration_ms.is_none());
        step.facet = bubble
            .get("display")
            .filter(|v| matches!(v["type"].as_str(), Some("chatgpt" | "antigravity")))
            .cloned();
        return Some(step);
    }
    if !text.trim().is_empty() {
        let mut step = base(StepKind::Text, "回复", clip(&crate::artifacts::enrich(&text), REPLY_TEXT_LIMIT));
        step.facet = bubble
            .get("display")
            .filter(|v| matches!(v["type"].as_str(), Some("chatgpt" | "antigravity")))
            .cloned();
        return Some(step);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn think(ms: i64, text: &str, at: &str) -> Value {
        json!({
            "type": 2, "capabilityType": 30, "createdAt": at,
            "thinking": { "text": text, "signature": "sig" },
            "thinkingDurationMs": ms,
        })
    }

    fn tool(name: &str, status: Option<&str>, at: &str) -> Value {
        let mut data = json!({ "name": name, "params": { "path": "a.rs" }, "toolIndex": 1 });
        if let Some(status) = status {
            data["status"] = json!(status);
        }
        json!({ "type": 2, "capabilityType": 15, "createdAt": at, "toolFormerData": data })
    }

    /// `createdAt` 要跟 `composerData.lastUpdatedAt`（毫秒）比先后，得先换到同一把尺上。
    /// 参考值是本机实测的那条残骸：`2026-09-06T10:05:18.348Z` = 1788689118348
    /// （Python `datetime.fromisoformat(...).timestamp()` 核对过）。
    #[test]
    fn iso_utc_to_ms_parses_cursor_created_at() {
        assert_eq!(
            iso_utc_to_ms("2026-09-06T10:05:18.348Z"),
            Some(1_788_689_118_348)
        );
        assert_eq!(iso_utc_to_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            iso_utc_to_ms("1970-01-01T00:00:00.5Z"),
            Some(500),
            "不足三位小数补零"
        );
        assert_eq!(
            iso_utc_to_ms("2026-09-06T10:05:18.348271Z"),
            Some(1_788_689_118_348),
            "多于三位小数截断到毫秒"
        );
        assert_eq!(
            iso_utc_to_ms("2000-02-29T12:00:00.000Z"),
            Some(951_825_600_000),
            "闰日"
        );
        assert_eq!(
            iso_utc_to_ms("  2026-09-06T10:05:18.348Z "),
            Some(1_788_689_118_348)
        );

        // 认不出的一律 None：调用方拿它判「死在中止之前」，不能把垃圾当 0 去比。
        assert_eq!(iso_utc_to_ms(""), None);
        assert_eq!(iso_utc_to_ms("2026-09-06T10:05:18.348"), None, "没有 Z");
        assert_eq!(
            iso_utc_to_ms("2026-09-06T10:05:18.348+08:00"),
            None,
            "带时区偏移"
        );
        assert_eq!(iso_utc_to_ms("2026-09-06 10:05:18Z"), None);
        assert_eq!(iso_utc_to_ms("2026-13-06T10:05:18Z"), None, "月份越界");
        assert_eq!(iso_utc_to_ms("2026-09-06T25:05:18Z"), None, "小时越界");
        assert_eq!(iso_utc_to_ms("2026-09-06T10:05:18.Z"), None, "空小数");
        assert_eq!(iso_utc_to_ms("2026-09-06T10:05:18.3a8Z"), None);
        assert_eq!(iso_utc_to_ms("1788692718348"), None);
    }

    #[test]
    fn ms_to_iso_utc_roundtrips_cursor_created_at() {
        for ms in [0, 500, 951_825_600_000, 1_788_689_118_348] {
            assert_eq!(iso_utc_to_ms(&ms_to_iso_utc(ms)), Some(ms));
        }
    }

    #[test]
    fn step_from_stream_infers_kind_from_content() {
        let at = "2026-09-08T09:00:00.000Z";
        let think = step_from_stream(
            &json!({ "bubbleId": "t1", "type": 2, "text": "", "thinking": "先看看" }),
            at,
        )
        .expect("思考");
        assert_eq!(think.kind, StepKind::Think);
        assert_eq!(think.detail, "先看看");
        assert!(think.live);
        assert!(think.duration_ms.is_none());

        let settled = step_from_stream(
            &json!({
                "bubbleId": "t1",
                "type": 2,
                "text": "",
                "thinking": "先看看",
                "thinkingDurationMs": 800,
                "createdAt": "2026-09-08T09:00:01.000Z"
            }),
            at,
        )
        .expect("落定思考");
        assert_eq!(settled.duration_ms, Some(800));
        assert!(!settled.live);
        assert_eq!(settled.created_at, "2026-09-08T09:00:01.000Z");

        let tool = step_from_stream(
            &json!({
                "bubbleId": "x1", "type": 2, "text": "", "thinking": "",
                "tool": { "name": "read_file_v2", "status": "loading", "arg": "src/a.rs" },
                "toolResult": ""
            }),
            at,
        )
        .expect("工具");
        assert_eq!(tool.kind, StepKind::Tool);
        assert_eq!(tool.status.as_deref(), Some("loading"));
        assert_eq!(tool.detail, "src/a.rs");
        assert!(tool.live);

        let done = step_from_stream(
            &json!({
                "bubbleId": "x1", "type": 2, "text": "", "thinking": "",
                "tool": { "name": "read_file_v2", "status": "completed", "arg": "src/a.rs" },
            }),
            at,
        )
        .expect("落定工具");
        assert!(!done.live);
        assert_eq!(done.status.as_deref(), Some("completed"));

        let reply = step_from_stream(
            &json!({ "bubbleId": "r1", "type": 2, "text": "改好了", "thinking": "" }),
            at,
        )
        .expect("正文");
        assert_eq!(reply.kind, StepKind::Text);
        assert_eq!(reply.detail, "改好了");

        assert!(
            step_from_stream(
                &json!({ "bubbleId": "z", "type": 2, "text": "", "thinking": "" }),
                at
            )
            .is_none(),
            "全空跳过"
        );
        assert!(
            step_from_stream(&json!({ "type": 2, "text": "没 id" }), at).is_none(),
            "没 bubbleId 不panic"
        );
    }

    #[test]
    fn the_four_known_shapes_all_map_to_a_step() {
        let user =
            json!({ "type": 1, "createdAt": "2026-08-04T00:00:00.000Z", "text": "帮我改一下" });
        let text = json!({ "type": 2, "createdAt": "2026-08-04T00:00:03.000Z", "text": "改好了" });

        let d = digest(&[
            ("b3".into(), text),
            ("b1".into(), user),
            (
                "b2".into(),
                think(1200, "先看看现有实现", "2026-08-04T00:00:01.000Z"),
            ),
            (
                "b4".into(),
                tool(
                    "read_file_v2",
                    Some("completed"),
                    "2026-08-04T00:00:02.000Z",
                ),
            ),
        ]);

        assert!(d.unknown.is_empty(), "{:?}", d.unknown);
        // 按 createdAt 排序，与塞进去的顺序无关。
        let kinds: Vec<StepKind> = d.steps.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                StepKind::User,
                StepKind::Think,
                StepKind::Tool,
                StepKind::Text
            ]
        );
        assert_eq!(d.steps[1].duration_ms, Some(1200));
        assert_eq!(d.steps[2].label, "read_file_v2");
        assert_eq!(d.steps[2].status.as_deref(), Some("completed"));
    }

    #[test]
    fn a_tool_without_a_status_is_still_running() {
        // 服务端只在收尾时写 status。没有它不代表这一步坏了，代表它还在跑——
        // 判成未知会让进行中的那一步从界面上消失，恰恰是最该看见的那一步。
        let d = digest(&[(
            "b1".into(),
            tool("run_terminal_command_v2", None, "2026-08-04T00:00:00.000Z"),
        )]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].status.as_deref(), Some("running"));
    }

    #[test]
    fn unknown_capability_types_are_counted_not_silently_dropped() {
        // 安静丢掉的话，界面上是一个空面板，而用户会读成「这个任务没干活」。
        let weird =
            json!({ "type": 2, "capabilityType": 99, "createdAt": "2026-08-04T00:00:00.000Z" });
        let d = digest(&[("b1".into(), weird.clone()), ("b2".into(), weird)]);
        assert!(d.steps.is_empty());
        assert_eq!(d.unknown.get("type=2 capabilityType=99"), Some(&2));
    }

    #[test]
    fn long_content_is_clipped_by_characters_not_bytes() {
        let long = "钉".repeat(THINK_LIMIT + 50);
        let d = digest(&[("b1".into(), think(1, &long, "2026-08-04T00:00:00.000Z"))]);
        let detail = &d.steps[0].detail;
        // 按字节切中文会切出半个字，直接是非法 UTF-8。
        assert_eq!(detail.chars().count(), THINK_LIMIT + 1);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn an_assistant_reply_gets_a_much_longer_leash_than_a_tool_argument() {
        // 用户要的是「结论也要完整镜像」。实测最长的一条正文 5514 字（本机最大的
        // 40 个对话、13508 条正文），按 400 砍就是把一次完整回答砍成一行。
        let long = "结".repeat(5_514);
        let bubble = json!({ "type": 2, "createdAt": "2026-08-04T00:00:00.000Z", "text": long });
        let d = digest(&[("b1".into(), bubble)]);
        let detail = &d.steps[0].detail;
        assert_eq!(d.steps[0].kind, StepKind::Text);
        assert_eq!(
            detail.chars().count(),
            5_514,
            "实测最长的那条正文得原样过去，一个字都不许省"
        );
        assert!(
            !detail.ends_with('…'),
            "没到上限就不该有省略号：{}",
            &detail[..12]
        );
    }

    #[test]
    fn even_the_assistant_reply_still_has_a_ceiling() {
        // 放宽不等于取消：几百 KB 的正文照样得挡在后端，否则一屏 200 步能把事件撑爆。
        let huge = "长".repeat(REPLY_TEXT_LIMIT * 3);
        let bubble = json!({ "type": 2, "createdAt": "2026-08-04T00:00:00.000Z", "text": huge });
        let d = digest(&[("b1".into(), bubble)]);
        let detail = &d.steps[0].detail;
        assert_eq!(detail.chars().count(), REPLY_TEXT_LIMIT + 1);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn the_reply_carries_the_turn_duration_that_cursor_itself_recorded() {
        // 抬头那个耗时只能来自这儿。自己按 `createdAt` 跨度算的话恒等于 0：
        // Cursor 把一批工具气泡在同一次刷盘里写下（实测 44 段里 40 段跨度不到 1 秒）。
        let bubble = json!({
            "type": 2, "createdAt": "2026-08-13T00:00:00.000Z",
            "text": "改完了", "turnDurationMs": 67_000,
        });
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].kind, StepKind::Text);
        assert_eq!(
            d.steps[0].duration_ms,
            Some(67_000),
            "回合耗时得原样带上来，前端才有得显示"
        );
    }

    #[test]
    fn a_reply_without_a_turn_duration_reports_nothing_rather_than_zero() {
        // 实测一个回合只有最后那条正文带 `turnDurationMs`，回合中间那些正文没有。
        // 缺了就得是 `None`：`Some(0)` 会在抬头上画出一个「0s」，比不说更糟。
        let bubble =
            json!({ "type": 2, "createdAt": "2026-08-13T00:00:00.000Z", "text": "先看一眼" });
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].duration_ms, None);
    }

    #[test]
    fn the_user_bubble_keeps_the_short_limit() {
        // 正文放宽了，用户那条**没有**跟着放宽：它在镜像里是右侧一个气泡，
        // 长文照原样铺会把过程挤没，而它在 Cursor 界面上本来就在，不是唯一来源。
        let long = "问".repeat(USER_TEXT_LIMIT + 500);
        let bubble = json!({ "type": 1, "createdAt": "2026-08-04T00:00:00.000Z", "text": long });
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].kind, StepKind::User);
        assert_eq!(d.steps[0].detail.chars().count(), USER_TEXT_LIMIT + 1);
    }

    /// 后台任务跑完时 Cursor 替用户发的那条回合触发消息，形状照真库抄。
    fn task_notification(tail: &str) -> Value {
        let text = format!(
            "<timestamp>Thursday, Aug 13, 2026, 6:33 PM (UTC+8)</timestamp>\n\
             <system_notification>\nThe following task has finished.\n\
             <task>\nkind: shell\nstatus: success\n</task>\n</system_notification>\n\
             <user_query>Briefly inform the user about the task result</user_query>{tail}"
        );
        json!({ "type": 1, "createdAt": "2026-08-13T00:00:00.000Z", "text": text })
    }

    #[test]
    fn the_background_task_notification_is_not_shown_as_something_the_user_said() {
        // 那不是用户敲的，是 Cursor 替他发的回合触发消息（真库 290 条）。
        // 原样铺出来，右侧就是一堵几百字的 XML 墙——Cursor 自己的界面上根本不显示。
        let d = digest(&[("b1".into(), task_notification(""))]);
        assert!(d.steps.is_empty(), "{:?}", d.steps);
        // 丢掉≠没认出来：混进 `unknown` 会把「Cursor 是不是升级了」这个信号搞废。
        assert!(d.unknown.is_empty(), "{:?}", d.unknown);
    }

    #[test]
    fn a_real_sentence_typed_alongside_the_notification_still_shows() {
        // 判据是「剥完还剩什么」而不是「见到 system_notification 就丢」。真库里
        // 剩余为空的是 290/290，但这条钉死：万一哪天用户在播报旁边自己敲了一句，
        // 那句是这一轮唯一的人话，丢了就等于把用户的话吃了。
        let d = digest(&[("b1".into(), task_notification("\n顺手把 clippy 也跑一遍"))]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].kind, StepKind::User);
        assert_eq!(d.steps[0].detail, "顺手把 clippy 也跑一遍");
    }

    #[test]
    fn an_ordinary_message_is_not_touched_by_the_scaffold_stripper() {
        // 剥壳只认「开头就是 <timestamp>」这一种形状。用户正文里凑巧提到
        // `<system_notification>` 这个词（比如正在讨论这段代码）不该被吃掉。
        let text = "为什么 <system_notification> 那种消息会显示出来？";
        let bubble = json!({ "type": 1, "createdAt": "2026-08-13T00:00:00.000Z", "text": text });
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].detail, text);
    }

    #[test]
    fn a_scaffold_block_that_never_closes_does_not_leak_half_an_xml_tag() {
        // 截断/刷盘刷一半都可能留下没闭合的开标签。剩下的整段按脚手架处理，
        // 总好过把半截 `<system_notification>` 铺到界面上。
        let text = "<timestamp>x</timestamp>\n<system_notification>\nThe following task";
        let bubble = json!({ "type": 1, "createdAt": "2026-08-13T00:00:00.000Z", "text": text });
        let d = digest(&[("b1".into(), bubble)]);
        assert!(d.steps.is_empty(), "{:?}", d.steps);
        assert!(d.unknown.is_empty(), "{:?}", d.unknown);
    }

    #[test]
    fn a_notification_without_a_timestamp_is_still_scaffolding() {
        // 3.18.9 真库（对话 8c668752，2026-09-08 10:13）：后台任务播报直接以
        // <system_notification> 开头，前面没有 <timestamp> 块。照原样铺出来就是那堵墙。
        let bare = "<system_notification>\nThe following task has finished. If you were already aware, \
                    ignore this notification and do not restate prior responses.\n\n<task>\nkind: shell\n\
                    status: failed\n</task>\n</system_notification>\n\
                    <user_query>Briefly inform the user about the task result</user_query>";
        assert_eq!(user_text(bare), None);
        let bubble = json!({ "type": 1, "createdAt": "2026-09-08T02:13:20.642Z", "text": bare });
        assert_eq!(user_question(&bubble), None);
        let d = digest(&[("b1".into(), bubble)]);
        assert!(d.steps.is_empty(), "{:?}", d.steps);
        assert!(d.unknown.is_empty(), "{:?}", d.unknown);

        // 播报旁边真敲了一句：那句留下。
        assert_eq!(
            user_text(&format!("{bare}\n然后把测试也跑一遍")).as_deref(),
            Some("然后把测试也跑一遍")
        );
        // 正文中间出现这个词不算脚手架开头。
        let mention = "为什么 <system_notification> 那种消息会显示出来？";
        assert_eq!(user_text(mention).as_deref(), Some(mention));
    }

    #[test]
    fn a_lean_timestamp_plus_briefly_inform_query_is_scaffolding() {
        let lean = "<timestamp>Friday, Sep 11, 2026, 10:57 AM (UTC+8)</timestamp>\n\
                    <user_query>Briefly inform the user about the task result and perform any follow-up actions (if needed). If there's no follow-ups needed, don't explicitly say that.</user_query>";
        assert_eq!(user_text(lean), None);
        assert!(is_cursor_task_scaffold(lean));
        assert!(!is_cursor_task_scaffold("顺手把测试也跑一遍"));
        assert!(!is_cursor_task_scaffold(&format!(
            "{lean}\n然后把测试也跑一遍"
        )));
    }

    #[test]
    fn user_question_reads_the_full_text_and_created_at_and_drops_scaffolding() {
        // 补回会话要的是完整正文，不按显示上限裁。
        let long: String = "问".repeat(USER_TEXT_LIMIT + 50);
        let bubble = json!({ "type": 1, "createdAt": "2026-09-07T02:17:55.743Z", "text": long });
        let (text, created_at) = user_question(&bubble).expect("user bubble");
        assert_eq!(text.chars().count(), USER_TEXT_LIMIT + 50);
        assert_eq!(created_at, "2026-09-07T02:17:55.743Z");
        assert_eq!(iso_utc_to_ms(&created_at), Some(1_788_747_475_743));

        // 后台任务播报那种伪用户气泡不是人问的。
        assert_eq!(user_question(&task_notification("")), None);
        // 播报旁边真敲了一句，那句留下。
        let (said, _) = user_question(&task_notification("\n顺手把 clippy 也跑一遍")).unwrap();
        assert_eq!(said, "顺手把 clippy 也跑一遍");
        // 助手气泡、缺 text 的用户气泡（只有 richText）都不算。
        assert_eq!(user_question(&json!({ "type": 2, "text": "答" })), None);
        assert_eq!(
            user_question(&json!({ "type": 1, "richText": "{\"root\":{}}" })),
            None
        );
        // createdAt 缺了给空串，不丢整条。
        assert_eq!(
            user_question(&json!({ "type": 1, "text": "问" })),
            Some(("问".to_string(), String::new()))
        );
    }

    #[test]
    fn user_images_prefers_context_selected_images_and_requires_a_path() {
        let bubble = json!({
            "type": 1,
            "text": "看这张",
            "images": [{ "uuid": "legacy", "path": "c:\\old.png" }],
            "context": {
                "selectedImages": [
                    { "uuid": "a", "path": "c:\\Users\\me\\a.png", "dimension": { "width": 1, "height": 1 } },
                    { "uuid": "b", "dimension": { "width": 2, "height": 2 } },
                    { "uuid": "c", "path": "   " }
                ]
            }
        });
        let images = user_images(&bubble);
        assert_eq!(images.len(), 1, "没有 path 的条目丢掉，且不回退顶层 images");
        assert_eq!(images[0]["path"], "c:\\Users\\me\\a.png");

        let stream = json!({
            "type": 1,
            "text": "流",
            "selectedImages": [{ "uuid": "s", "path": "c:\\stream.png" }],
            "images": []
        });
        assert_eq!(user_images(&stream)[0]["path"], "c:\\stream.png");

        let only_top = json!({
            "type": 1,
            "text": "旧",
            "images": [{ "uuid": "i", "path": "c:\\top.png" }]
        });
        assert_eq!(user_images(&only_top)[0]["path"], "c:\\top.png");
        assert!(user_images(&json!({ "type": 1, "text": "无图" })).is_empty());
    }

    #[test]
    fn a_known_tool_with_empty_params_shows_nothing_rather_than_a_pair_of_braces() {
        // 真机上这一行长成「修改 · {} → {}」。空壳 JSON 既没有信息也没有留白，
        // 而标签「修改」已经说了在干嘛。真库里这种空参数有 328 条。
        let mut bubble = tool(
            "edit_file_v2",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!("{}");
        bubble["toolFormerData"]["result"] = json!("{}");
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].detail, "", "{:?}", d.steps[0].detail);
    }

    #[test]
    fn a_known_tool_missing_its_key_field_does_not_dump_the_argument_json() {
        // `await` 实测 518 条是 `{"taskId":"","blockUntilMs":5000}`：认得出这个工具，
        // 只是 taskId 是空的。早先用 `?` 短路，和「没见过这个工具」返回同一个 None，
        // 于是整份参数 JSON 铺进过程行。
        let mut bubble = tool("await", Some("completed"), "2026-08-13T00:00:00.000Z");
        bubble["toolFormerData"]["params"] = json!(r#"{"taskId":"","blockUntilMs":5000}"#);
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].detail, "");
        assert!(
            !d.steps[0].detail.contains("blockUntilMs"),
            "{:?}",
            d.steps[0].detail
        );
    }

    #[test]
    fn the_tools_that_used_to_dump_json_now_read_as_a_sentence() {
        // 这几个是真机自检翻出来的：原先没映射，参数 JSON 直接铺在过程行里。
        // update_current_step 在真库里 376 条，是掉进兜底最多的那个。
        for (name, params, want) in [
            (
                "update_current_step",
                json!({"currentStep": "Exploring src structure"}),
                "Exploring src structure",
            ),
            (
                "web_search",
                json!({"searchTerm": "tauri nsis silent install"}),
                "tauri nsis silent install",
            ),
            (
                "web_fetch",
                json!({"url": "https://example.com/a.js"}),
                "https://example.com/a.js",
            ),
            (
                "search_conversations",
                json!({"query": "cursor-box"}),
                "cursor-box",
            ),
            (
                "switch_mode",
                json!({"fromModeId": "plan", "toModeId": "agent"}),
                "plan → agent",
            ),
        ] {
            let mut bubble = tool(name, Some("completed"), "2026-08-13T00:00:00.000Z");
            bubble["toolFormerData"]["params"] = json!(params.to_string());
            let d = digest(&[("b1".into(), bubble)]);
            assert_eq!(d.steps[0].detail, want, "{name} 这一行还是 JSON");
        }
    }

    #[test]
    fn expanded_body_returns_plan_markdown_for_the_hover_editor() {
        let mut bubble = tool("create_plan", Some("completed"), "2026-08-13T00:00:00.000Z");
        bubble["toolFormerData"]["params"] = json!(json!({
            "name": "镜像悬浮",
            "plan": "# 计划\n\n看改动"
        })
        .to_string());
        let d = digest(&[("b1".into(), bubble.clone())]);
        assert_eq!(d.steps[0].detail, "");
        let body = expanded_body(&bubble).expect("计划有展开体");
        assert_eq!(body["kind"], json!("markdown"));
        assert_eq!(body["title"], json!("镜像悬浮"));
        assert_eq!(body["text"], json!("# 计划\n\n看改动"));
        assert_eq!(body["truncated"], json!(false));
    }

    #[test]
    fn a_plan_document_does_not_get_pasted_into_the_process_list() {
        // `create_plan` 的参数就是整份计划书，实测单条上万字。铺出来会把这一段
        // 过程整个挤没，而「写了个计划」这件事标签已经说了。
        let mut bubble = tool("create_plan", Some("completed"), "2026-08-13T00:00:00.000Z");
        bubble["toolFormerData"]["params"] =
            json!(json!({ "plan": "计".repeat(9000) }).to_string());
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].detail, "");
    }

    #[test]
    fn an_unseen_tool_with_hollow_arguments_shows_nothing_not_a_pair_of_braces() {
        // 兜底那条路铺的是 JSON 原文，可参数本身是个空壳时铺出来的就是字面量
        //「{}」——既没有信息也没有留白。已知工具已经不走这条路了，所以这条只能
        // 拿没见过的工具来验；用已知工具验的话走的是另一条分支，撑不红。
        let mut bubble = tool(
            "some_brand_new_tool",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!("{}");
        bubble["toolFormerData"]["result"] = json!("{}");
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps[0].detail, "", "{:?}", d.steps[0].detail);
    }

    #[test]
    fn a_tool_nobody_has_ever_seen_still_shows_its_arguments() {
        // 兜底本身得留着：认不出的工具留白会被读成「这一步什么都没干」，
        // 而 JSON 原文好歹能看出它收了什么。别把这条一起收拾掉了。
        let mut bubble = tool(
            "some_brand_new_tool",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!(r#"{"shape":"unseen"}"#);
        let d = digest(&[("b1".into(), bubble)]);
        assert!(
            d.steps[0].detail.contains("unseen"),
            "{:?}",
            d.steps[0].detail
        );
    }

    #[test]
    fn a_tool_argument_did_not_get_the_reply_leash_by_accident() {
        // 「按 kind 分别定上限」最容易出的错是一改改到所有分支：单条 result 实测
        // 可达几百 KB，跟着放宽就是把整份工具输出搬进事件。
        let huge = "参".repeat(REPLY_TEXT_LIMIT);
        let mut bubble = tool(
            "run_terminal_command_v2",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!(json!({ "command": huge }).to_string());
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(
            d.steps[0].detail.chars().filter(|c| *c == '参').count(),
            PARAMS_LIMIT,
            "工具参数得维持小上限"
        );
    }

    #[test]
    fn clipping_costs_the_same_no_matter_how_long_the_text_is() {
        // 单条 `result` 实测可以是几百 KB。截断本身**不该按正文长度收费**——
        // 原先是先 `chars().count()` 数一遍再 `take`，于是首次订阅一个长对话时，
        // 上千条正文每条都要整整走两遍。
        //
        // 比的是**规模而不是绝对耗时**：绝对阈值在优化过的构建里松得抓不住这个回归
        //（40 万字走两遍也就几毫秒），而「长文本比短文本慢多少倍」是机器无关的。
        let short = "格".repeat(RESULT_LIMIT + 1);
        let long = "格".repeat(RESULT_LIMIT * 10_000);
        let rounds = 200;

        let time = |text: &str| {
            let started = std::time::Instant::now();
            for _ in 0..rounds {
                std::hint::black_box(clip(std::hint::black_box(text), RESULT_LIMIT));
            }
            started.elapsed()
        };
        // 预热，别把第一次的缺页算进去。
        time(&short);
        time(&long);

        let on_short = time(&short);
        let on_long = time(&long);
        assert!(
            on_long < on_short * 20,
            "正文长一万倍就慢这么多，说明截断又把整串走了一遍：短 {on_short:?} / 长 {on_long:?}"
        );
    }

    #[test]
    fn a_huge_tool_result_is_still_clipped_correctly() {
        // 用一个**没见过的**工具：认得出的工具早就不铺结果原文了，只有兜底那条路会，
        // 而截断正是发生在那条路上。拿已知工具来验，验的是一句空话。
        let huge = "格".repeat(400_000);
        let mut bubble = tool(
            "some_brand_new_tool",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        bubble["toolFormerData"]["result"] = json!(huge);

        let d = digest(&[("b1".into(), bubble)]);
        let detail = &d.steps[0].detail;
        assert!(detail.ends_with('…'), "{detail}");
        assert_eq!(
            detail.chars().filter(|c| *c == '格').count(),
            RESULT_LIMIT,
            "结果那一段就该留 {RESULT_LIMIT} 个字"
        );
    }

    #[test]
    fn a_tool_detail_carries_both_the_arguments_and_the_result() {
        // 参数与结果都按真库的键名给。用 `{"path":"a.rs"}` 那种谁都不认的形状，
        // 验的其实是 JSON 兜底，而不是「参数与结果各摘一句拼成一行」。
        let mut bubble = tool(
            "run_terminal_command_v2",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!({ "command": "cargo test -p linger" });
        bubble["toolFormerData"]["result"] = json!({ "output": "写了 12 行" });
        let d = digest(&[("b1".into(), bubble)]);
        let detail = &d.steps[0].detail;
        assert!(detail.contains("cargo test -p linger"), "{detail}");
        assert!(detail.contains("→ 写了 12 行"), "{detail}");

        // 只有 rawArgs 没有 params 的形态也认（实测两种都存在）。
        let mut raw = tool(
            "glob_file_search",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        raw["toolFormerData"]["params"] = Value::Null;
        raw["toolFormerData"]["rawArgs"] = json!("{\"globPattern\":\"**/*.rs\"}");
        let d = digest(&[("b1".into(), raw)]);
        assert!(
            d.steps[0].detail.contains("**/*.rs"),
            "{:?}",
            d.steps[0].detail
        );
    }

    #[test]
    fn an_empty_assistant_bubble_is_ignored_not_counted_as_drift() {
        // 真库里就有这种占位气泡（实测取样 60 个里有 1 个）。把它算进 unknown 的话，
        // 每个对话都会天然攒下几条「未识别」，而 unknown 唯一的用处是判「Cursor 升级没」。
        let empty = json!({ "type": 2, "createdAt": "2026-08-04T00:00:00.000Z" });
        let d = digest(&[("b1".into(), empty)]);
        assert!(d.steps.is_empty());
        assert!(
            d.unknown.is_empty(),
            "空的助手气泡不该算漂移证据：{:?}",
            d.unknown
        );
        // 不算漂移 ≠ 丢掉：它是空壳，得留给运行时重读（见下一条）。
        assert_eq!(d.pending, vec!["b1".to_string()]);

        // 有正文的同形状气泡照常认。
        let real = json!({ "type": 2, "createdAt": "2026-08-04T00:00:00.000Z", "text": "好了" });
        let d = digest(&[("b2".into(), real)]);
        assert_eq!(d.steps.len(), 1);
        assert!(d.pending.is_empty(), "有字的正文不是空壳");
    }

    #[test]
    fn an_empty_reply_bubble_is_pending_not_forgotten() {
        // 2026-09-07 实测（Cursor 3.18.9，本对话 `7ce85d91…`）：正文气泡在创建那一刻以
        // `text: ""` 落库，5.7 s 后的下一次刷盘才填上 69 个字。原先它被当成「本来就没内容」
        // 丢掉并记进 `seen`，之后永远不再读——live 视图里回合中间的助手正文整段缺失，
        // 重开会话才出现。空壳必须报出来，运行时才知道要回头看它。
        let shell = json!({ "type": 2, "createdAt": "2026-09-07T00:34:01.320Z", "text": "" });
        let d = digest(&[("0f915b33".into(), shell)]);
        assert!(d.steps.is_empty());
        assert!(d.unknown.is_empty());
        assert_eq!(d.pending, vec!["0f915b33".to_string()]);

        // 同一个气泡填上字之后就是正常的一步——运行时重读它走的就是这条路。
        let filled = json!({ "type": 2, "createdAt": "2026-09-07T00:34:01.320Z", "text": "第三个探针在录了" });
        let d = digest(&[("0f915b33".into(), filled)]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].kind, StepKind::Text);
        assert!(d.pending.is_empty());
    }

    #[test]
    fn an_empty_thinking_bubble_is_pending_too() {
        // 另一活跃对话（`d804d380…`）50 秒里思考气泡被回写 2 次：先落空壳、后补文字。
        let blank = json!({
            "type": 2, "capabilityType": 30, "createdAt": "2026-09-07T00:27:58.341Z",
            "thinking": { "text": "", "signature": "sig" }
        });
        let d = digest(&[("t1".into(), blank)]);
        assert!(d.steps.is_empty() && d.unknown.is_empty());
        assert_eq!(d.pending, vec!["t1".to_string()]);
    }

    #[test]
    fn a_scaffold_user_bubble_is_ignored_not_pending() {
        // 后台任务播报壳**永远**不会长出人话来，等它就是白等 3 分钟。它与助手空壳
        // 的区别正是「会不会变」——这条钉住两者不能混。
        let d = digest(&[("u1".into(), task_notification(""))]);
        assert!(d.steps.is_empty());
        assert!(d.unknown.is_empty());
        assert!(
            d.pending.is_empty(),
            "脚手架不该进待填名单：{:?}",
            d.pending
        );
    }

    #[test]
    fn pending_ids_come_back_in_input_order_alongside_real_steps() {
        // 一批里空壳与真步混着：真步照常入 steps，空壳按输入顺序入 pending，互不干扰。
        let d = digest(&[
            (
                "s2".into(),
                json!({ "type": 2, "createdAt": "2026-09-07T00:00:02.000Z", "text": "" }),
            ),
            (
                "s1".into(),
                json!({ "type": 2, "createdAt": "2026-09-07T00:00:01.000Z", "text": "有字" }),
            ),
            (
                "s3".into(),
                json!({ "type": 2, "capabilityType": 30, "createdAt": "2026-09-07T00:00:03.000Z",
                                   "thinking": { "text": "" } }),
            ),
            (
                "s4".into(),
                tool("read_file_v2", Some("loading"), "2026-09-07T00:00:04.000Z"),
            ),
        ]);
        assert_eq!(d.steps.len(), 2);
        assert_eq!(d.pending, vec!["s2".to_string(), "s3".to_string()]);
        assert!(d.unknown.is_empty());
    }

    /// 造一条带逐行 diff 的文件修改气泡。形状照实测：
    /// `additionalData.precomputedDiff.{hasChanges, lines[{content, modifiedLineNumber, type}]}`。
    fn edit_with_diff(kinds: &[&str]) -> Value {
        let lines: Vec<Value> = kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| json!({ "content": "x", "modifiedLineNumber": i + 1, "type": kind }))
            .collect();
        let mut bubble = tool(
            "edit_file_v2",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["additionalData"] =
            json!({ "precomputedDiff": { "hasChanges": true, "lines": lines } });
        bubble
    }

    #[test]
    fn a_file_edit_carries_the_added_and_removed_line_counts() {
        // Cursor 没存现成的数字（探针结论），只能按逐行 diff 的 type 数。
        let d = digest(&[(
            "b1".into(),
            edit_with_diff(&["added", "added", "removed", "added"]),
        )]);
        assert_eq!(d.steps[0].added, Some(3));
        assert_eq!(d.steps[0].removed, Some(1));

        let json = d.steps[0].to_json();
        assert_eq!(json["added"], json!(3), "前端画徽标读的就是这两个键");
        assert_eq!(json["removed"], json!(1));
    }

    #[test]
    fn a_tool_without_the_precomputed_diff_reports_no_counts_at_all() {
        // 实测只有约三成的文件修改气泡带这份 diff。取不到就是取不到——
        // 别拿 0 冒充，`+0 −0` 会被读成「这次修改一行都没改」。
        let plain = digest(&[(
            "b1".into(),
            tool(
                "edit_file_v2",
                Some("completed"),
                "2026-08-13T00:00:00.000Z",
            ),
        )]);
        assert_eq!(plain.steps[0].added, None);
        assert_eq!(plain.steps[0].removed, None);
        assert_eq!(plain.steps[0].to_json()["added"], Value::Null);

        // 有 diff 但一行都没动，同样不画。
        let quiet = digest(&[("b1".into(), edit_with_diff(&["unchanged", "context"]))]);
        assert_eq!(quiet.steps[0].added, None);
        assert_eq!(quiet.steps[0].removed, None);
    }

    #[test]
    fn only_tool_steps_ever_carry_line_counts() {
        // 思考 / 正文 / 用户消息都不该冒出徽标字段来。
        let d = digest(&[
            ("b1".into(), think(10, "想想", "2026-08-13T00:00:00.000Z")),
            (
                "b2".into(),
                json!({ "type": 2, "createdAt": "2026-08-13T00:00:01.000Z", "text": "好了" }),
            ),
            (
                "b3".into(),
                json!({ "type": 1, "createdAt": "2026-08-13T00:00:02.000Z", "text": "改一下" }),
            ),
        ]);
        assert!(d
            .steps
            .iter()
            .all(|s| s.added.is_none() && s.removed.is_none()));
    }

    #[test]
    fn a_deleted_line_counts_as_removed_under_either_spelling() {
        // 取样 21 万行清一色 `added`，`removed` 这条路径没有真实样本；
        // 两种拼写都认是防御性写法——这条测试守的是「以后真出现了别漏数」。
        let d = digest(&[(
            "b1".into(),
            edit_with_diff(&["deleted", "removed", "added"]),
        )]);
        assert_eq!(d.steps[0].removed, Some(2));
        assert_eq!(d.steps[0].added, Some(1));
    }

    #[test]
    fn a_bubble_without_a_type_is_unknown_rather_than_a_panic() {
        let d = digest(&[(
            "b1".into(),
            json!({ "createdAt": "2026-08-04T00:00:00.000Z" }),
        )]);
        assert!(d.steps.is_empty());
        assert_eq!(d.unknown.get("type=? capabilityType=-"), Some(&1));
    }

    /// 真库里的形态：`params` 是**一段 JSON 文本**，不是对象。
    fn tool_with(name: &str, params: Value, result: Value) -> Value {
        let mut bubble = tool(name, Some("completed"), "2026-08-13T00:00:00.000Z");
        bubble["toolFormerData"]["params"] = json!(params.to_string());
        if !result.is_null() {
            bubble["toolFormerData"]["result"] = json!(result.to_string());
        }
        bubble
    }

    fn detail_of(bubble: Value) -> String {
        digest(&[("b1".into(), bubble)]).steps[0].detail.clone()
    }

    /// 「向用户提问」不是重复展示，不能像 `wait_for_user_input` 那样滤掉。
    ///
    /// 实测（`store` 的 `which_tool_bubbles_repeat_what_the_user_typed` 探针）：132 条
    /// `ask_question` 里 19 条带用户回答，与 `type=1` 用户气泡重复的 **0** 条——回答只存在
    /// 工具结果里。滤掉这类工具就是把用户自己说的话丢了。
    #[test]
    fn asking_the_user_shows_both_the_question_and_the_answer() {
        let detail = detail_of(tool_with(
            "ask_question",
            json!({ "title": "确认上游身份模型", "questions": [{ "prompt": "按哪个来？" }] }),
            json!({ "answers": [{ "freeformText": "按 composerId 来" }] }),
        ));
        assert_eq!(detail, "确认上游身份模型\n→ 答：按 composerId 来");
    }

    #[test]
    fn an_unanswered_question_does_not_invent_an_answer() {
        let detail = detail_of(tool_with(
            "ask_question",
            json!({ "title": "确认上游身份模型" }),
            json!({ "answers": [{ "freeformText": "   " }] }),
        ));
        assert_eq!(detail, "确认上游身份模型");
    }

    #[test]
    fn a_read_step_names_the_file_instead_of_dumping_the_arguments() {
        // 面板上原先是 `{"targetFile":"C:\\Users\\Administrator\\AppData\\Local\\Temp\\…`，
        // 又长又不是人话。字段名来自探针：读文件是 `targetFile`。
        let detail = detail_of(tool_with(
            "read_file_v2",
            json!({
                "targetFile": "C:\\Users\\Administrator\\AppData\\Local\\Temp\\linger-final.png",
                "charsLimit": 1_000_000,
                "effectiveUri": "C:\\Users\\Administrator\\AppData\\Local\\Temp\\linger-final.png"
            }),
            json!({ "contents": "[Image file - binary data]", "totalLinesInFile": 0 }),
        ));
        assert_eq!(detail, "Temp/linger-final.png", "{detail}");
        assert!(!detail.contains("AppData"), "长路径没压短：{detail}");
        assert!(!detail.contains('{'), "还在倒 JSON：{detail}");
        // 二进制文件读出来 0 行，报「共 0 行」像读空了，所以不报。
        assert!(!detail.contains('行'), "{detail}");

        // 有行范围就报出来，offset 实测 0 基，显示成 1 基。
        let ranged = detail_of(tool_with(
            "read_file_v2",
            json!({ "targetFile": "src/mirror/model.rs", "offset": 20, "limit": 20 }),
            json!({ "contents": "…", "totalLinesInFile": 900 }),
        ));
        assert_eq!(
            ranged, "mirror/model.rs · 第 21–40 行\n→ 共 900 行",
            "{ranged}"
        );
    }

    #[test]
    fn a_terminal_step_shows_the_command_and_only_the_first_line_of_output() {
        let detail = detail_of(tool_with(
            "run_terminal_command_v2",
            json!({
                "command": "node tools/panel-smoke.cjs",
                "cwd": "C:\\lcc\\workspace\\empty\\linger",
                "options": { "timeout": 10000 },
                "parsingResult": { "executableCommands": [] }
            }),
            json!({ "output": "烟测通过\r\n第二行不该出现\r\n", "exitCode": 0, "rejected": false }),
        ));
        assert_eq!(detail, "node tools/panel-smoke.cjs\n→ 烟测通过", "{detail}");
        assert!(!detail.contains("rejected"), "结果还在倒 JSON：{detail}");
        assert!(!detail.contains("cwd"), "参数还在倒 JSON：{detail}");

        // 非零退出码要报出来——那一行原先只能从 JSON 里认。
        let failed = detail_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": "cargo test" }),
            json!({ "output": "test result: FAILED", "exitCode": 101, "rejected": false }),
        ));
        assert_eq!(
            failed, "cargo test\n→ 退出码 101 · test result: FAILED",
            "{failed}"
        );

        // 用户按了「拒绝」：没有 output，也得说清楚。
        let rejected = detail_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": "rm -rf /" }),
            json!({ "rejected": true }),
        ));
        assert_eq!(rejected, "rm -rf /\n→ 已拒绝执行", "{rejected}");
    }

    #[test]
    fn an_edit_step_names_the_file_and_leaves_the_line_counts_to_the_badge() {
        // `relativeWorkspacePath` 这名字骗人，实测里面是绝对路径。
        let detail = detail_of(tool_with(
            "edit_file_v2",
            json!({
                "relativeWorkspacePath": "C:\\lcc\\workspace\\cursor-box\\src\\gateway-shim\\httpsHook.ts",
                "noCodeblock": true
            }),
            json!({ "afterContentId": "composer.content.8099b9e6", "beforeContentId": "composer.content.4bdbe135" }),
        ));
        // 结果里那两个 contentId 对用户毫无意义，一个字都不该出现。
        assert_eq!(detail, "gateway-shim/httpsHook.ts", "{detail}");

        let deleted = detail_of(tool_with(
            "delete_file",
            json!({ "relativeWorkspacePath": "docs/plans/旧计划.md" }),
            Value::Null,
        ));
        assert_eq!(deleted, "plans/旧计划.md", "{deleted}");
    }

    #[test]
    fn search_steps_show_the_query_not_the_switches() {
        let grep = detail_of(tool_with(
            "ripgrep_raw_search",
            json!({
                "pattern": "lingerChatMirror",
                "path": "C:\\lcc\\workspace\\empty\\linger\\frontend\\assets",
                "outputMode": "content",
                "caseInsensitive": false
            }),
            Value::Null,
        ));
        assert_eq!(grep, "lingerChatMirror · frontend/assets", "{grep}");

        let glob = detail_of(tool_with(
            "glob_file_search",
            json!({ "globPattern": "*.mjs", "targetDirectory": "C:\\lcc\\workspace\\cursor-box" }),
            json!({ "directories": [{ "absPath": "C:\\lcc", "files": [], "totalFiles": 7 }] }),
        ));
        assert_eq!(
            glob, "*.mjs · workspace/cursor-box\n→ 命中 7 个文件",
            "{glob}"
        );
    }

    #[test]
    fn the_bookkeeping_tools_get_a_count_rather_than_their_whole_payload() {
        let todos = detail_of(tool_with(
            "todo_write",
            json!({ "merge": true, "todos": [{ "id": "a" }, { "id": "b" }, { "id": "c" }] }),
            json!({ "success": true, "finalTodos": [] }),
        ));
        assert_eq!(todos, "3 条待办", "{todos}");

        // MCP 工具的名字本身已经把服务与工具说清了，参数里那份嵌套 JSON 不值得铺。
        let mcp = detail_of(tool_with(
            "mcp-linger-wait_for_user_input",
            json!({ "tools": [{ "name": "wait_for_user_input", "parameters": "{\"message\":\"…\"}" }] }),
            json!({ "result": "{\"content\":[…]}" }),
        ));
        assert_eq!(mcp, "", "MCP 那一行只该剩工具名：{mcp}");
    }

    #[test]
    fn an_unknown_tool_falls_back_to_the_old_clipped_json_rather_than_going_blank() {
        // 认不出的工具留白会被读成「这一步什么都没干」，比一段 JSON 更糟。
        let detail = detail_of(tool_with(
            "some_tool_cursor_added_next_month",
            json!({ "whatever": "值" }),
            json!({ "ok": true }),
        ));
        assert!(detail.contains("whatever"), "{detail}");
        assert!(detail.contains("→"), "结果那半截也该退回来：{detail}");
    }

    #[test]
    fn arguments_too_big_to_parse_fall_back_instead_of_being_scanned() {
        // `edit_file_v2` 的参数里有 `streamingContent`（正在写入的整份文件）。
        // 不设闸就是按正文长度收费，首次订阅一个长对话要过上千条。
        let huge = "格".repeat(ARGS_PARSE_LIMIT);
        let mut bubble = tool(
            "edit_file_v2",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!(json!({
            "relativeWorkspacePath": "a/b.rs",
            "streamingContent": huge
        })
        .to_string());
        let detail = detail_of(bubble);
        assert!(
            detail.chars().count() <= PARAMS_LIMIT + 1,
            "没截断：{}",
            detail.chars().count()
        );
        assert!(detail.ends_with('…'), "{detail}");
    }

    #[test]
    fn a_thinking_bubble_with_no_text_is_dropped_not_drawn_as_an_empty_row() {
        // 实测 6466 条思考气泡里 5902 条没有 `thinking.text`（正文也没搬去
        // `allThinkingBlocks` 或顶层 `text`，就是没有）。以前它们会画成一行
        // 只有「思考」两个字的空行；更糟的是前端「没时长就当还在想」，
        // 空思考会让「正在执行」永远转下去。
        let blank = json!({
            "type": 2, "capabilityType": 30, "createdAt": "2026-08-13T00:00:00.000Z",
            "thinking": { "text": "", "signature": "sig" },
            "thinkingDurationMs": 1200,
            "allThinkingBlocks": [], "text": ""
        });
        let d = digest(&[("b1".into(), blank)]);
        assert!(d.steps.is_empty(), "{:?}", d.steps);
        // 丢掉≠未识别：unknown 只用来判「Cursor 升级没」，掺了噪音这个信号就废了。
        assert!(d.unknown.is_empty(), "{:?}", d.unknown);

        // 只有空白也算空。
        let spaces = json!({
            "type": 2, "capabilityType": 30, "createdAt": "2026-08-13T00:00:00.000Z",
            "thinking": { "text": "  \n ", "signature": "sig" }
        });
        let d = digest(&[("b1".into(), spaces)]);
        assert!(d.steps.is_empty() && d.unknown.is_empty());

        // 有正文的照旧留着，别把好的一起丢了。
        let d = digest(&[(
            "b1".into(),
            think(1200, "先看看现有实现", "2026-08-13T00:00:00.000Z"),
        )]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].detail, "先看看现有实现");
    }

    #[test]
    fn think_text_falls_back_to_all_thinking_blocks() {
        let bubble = json!({
            "type": 2, "capabilityType": 30, "createdAt": "2026-08-13T00:00:00.000Z",
            "thinking": { "text": "", "signature": "sig" },
            "allThinkingBlocks": [
                { "text": "先看这里" },
                "再看那里"
            ]
        });
        let d = digest(&[("b1".into(), bubble)]);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].detail, "先看这里\n\n再看那里");
    }

    #[test]
    fn a_short_path_keeps_the_last_two_segments() {
        assert_eq!(short_path("C:\\a\\b\\c\\d.rs"), "c/d.rs");
        assert_eq!(short_path("/usr/local/lib/x.so"), "lib/x.so");
        assert_eq!(short_path("d.rs"), "d.rs");
        assert_eq!(short_path("./a/b.rs"), "a/b.rs");
        // 只有一段目录时不该凭空造出个空段来。
        assert_eq!(short_path("a/b.rs"), "a/b.rs");
        assert_eq!(short_path(""), "");
    }

    // ── 展开体（mirror_step_body 那条链）─────────────────────────────────────

    #[test]
    fn an_edit_with_a_diff_is_expandable_and_one_without_is_not() {
        let d = digest(&[("b1".into(), edit_with_diff(&["added"]))]);
        assert!(d.steps[0].expandable, "带逐行差异的修改该亮展开点");

        // 局部替换式修改（历史约七成）没有 precomputedDiff——库里没有的不编。
        let d = digest(&[(
            "b1".into(),
            tool(
                "edit_file_v2",
                Some("completed"),
                "2026-08-13T00:00:00.000Z",
            ),
        )]);
        assert!(!d.steps[0].expandable, "没有差异数据就不该亮");

        let d = digest(&[(
            "b1".into(),
            tool("delete_file", Some("completed"), "2026-08-13T00:00:00.000Z"),
        )]);
        assert!(!d.steps[0].expandable);
    }

    #[test]
    fn a_multi_line_terminal_output_makes_the_run_step_expandable() {
        let d = digest(&[(
            "b1".into(),
            tool_with(
                "run_terminal_command_v2",
                json!({ "command": "cargo test" }),
                json!({ "output": "第一行\n第二行", "exitCode": 0 }),
            ),
        )]);
        assert!(
            d.steps[0].expandable,
            "行内只显示首行，第二行只有点开才看得到"
        );

        // 一行短输出 + 短命令：行内已经全部显示了，点开没有更多，不亮。
        let d = digest(&[(
            "b1".into(),
            tool_with(
                "run_terminal_command_v2",
                json!({ "command": "git status" }),
                json!({ "output": "clean", "exitCode": 0 }),
            ),
        )]);
        assert!(!d.steps[0].expandable, "没截掉任何东西就不该亮");
    }

    #[test]
    fn a_long_command_alone_makes_the_run_step_expandable() {
        // 命令本身超过行内截断（PARAMS_LIMIT）时，就算一点输出都还没有，点开也有意义。
        let long = "x".repeat(PARAMS_LIMIT + 1);
        let d = digest(&[(
            "b1".into(),
            tool_with(
                "run_terminal_command_v2",
                json!({ "command": long }),
                Value::Null,
            ),
        )]);
        assert!(d.steps[0].expandable);
    }

    #[test]
    fn a_short_think_is_not_expandable_but_a_long_one_is() {
        let d = digest(&[(
            "b1".into(),
            think(900, "短想法", "2026-08-13T00:00:00.000Z"),
        )]);
        assert!(!d.steps[0].expandable, "行内已完整显示的思考点开没有更多");

        let long = "想".repeat(THINK_LIMIT + 1);
        let d = digest(&[("b1".into(), think(900, &long, "2026-08-13T00:00:00.000Z"))]);
        assert!(d.steps[0].expandable);
        // 行内那份确实被截了，展开那份才是全文。
        assert!(d.steps[0].detail.ends_with('…'));
        assert_eq!(
            d.steps[0].think_full_text().chars().count(),
            THINK_LIMIT + 1
        );
        let body = expanded_think_from_step(&d.steps[0]).expect("超长思考该有展开体");
        assert_eq!(body["kind"], json!("think"));
        assert_eq!(
            body["text"].as_str().unwrap().chars().count(),
            THINK_LIMIT + 1
        );
    }

    #[test]
    fn keep_longer_think_takes_the_longer_text_and_leaves_duration() {
        let mut short = step_of(think(800, "先", "2026-08-13T00:00:00.000Z"));
        let long = step_of(think(0, "先看看现有实现", "2026-08-13T00:00:01.000Z"));
        assert!(short.keep_longer_think(&long));
        assert_eq!(short.detail, "先看看现有实现");
        assert_eq!(short.duration_ms, Some(800));
        assert!(!short.keep_longer_think(&step_of(think(100, "先", "2026-08-13T00:00:02.000Z"))));
    }

    #[test]
    fn the_step_json_carries_the_expandable_flag() {
        let d = digest(&[("b1".into(), edit_with_diff(&["added"]))]);
        assert_eq!(d.steps[0].to_json()["expandable"], json!(true));
    }

    #[test]
    fn expanded_body_gives_a_diff_with_line_numbers_and_signs() {
        let body = expanded_body(&edit_with_diff(&["added", "removed"])).expect("有差异就有展开体");
        assert_eq!(body["kind"], json!("diff"));
        assert_eq!(body["total"], json!(2));
        assert_eq!(body["truncated"], json!(false));
        let lines = body["lines"].as_array().unwrap();
        assert_eq!(lines[0]["t"], json!("+"));
        assert_eq!(lines[0]["n"], json!(1));
        assert_eq!(lines[1]["t"], json!("-"));
    }

    #[test]
    fn a_huge_diff_is_truncated_but_says_how_many_lines_it_really_had() {
        let kinds: Vec<&str> = std::iter::repeat_n("added", DIFF_LINES_LIMIT + 50).collect();
        let body = expanded_body(&edit_with_diff(&kinds)).unwrap();
        assert_eq!(body["lines"].as_array().unwrap().len(), DIFF_LINES_LIMIT);
        assert_eq!(body["total"], json!(DIFF_LINES_LIMIT + 50));
        assert_eq!(body["truncated"], json!(true));
    }

    #[test]
    fn a_diff_line_keeps_its_indentation() {
        // clip 会 trim，差异行不能走它：行首缩进是代码的一部分。CRLF 的 \r 要去掉，
        // 不然等宽块里每行尾巴上都挂着一个不可见字符。
        let mut bubble = edit_with_diff(&["added"]);
        bubble["toolFormerData"]["additionalData"]["precomputedDiff"]["lines"][0]["content"] =
            json!("    缩进的一行\r");
        let body = expanded_body(&bubble).unwrap();
        assert_eq!(body["lines"][0]["s"], json!("    缩进的一行"));
    }

    #[test]
    fn expanded_body_gives_the_full_command_and_output_for_a_terminal_step() {
        let body = expanded_body(&tool_with(
            "run_terminal_command_v2",
            json!({ "command": "cargo test -p linger" }),
            json!({ "output": "第一行\n第二行\n第三行", "exitCode": 101 }),
        ))
        .expect("有命令有输出就有展开体");
        assert_eq!(body["kind"], json!("term"));
        assert_eq!(body["command"], json!("cargo test -p linger"));
        assert_eq!(body["output"], json!("第一行\n第二行\n第三行"));
        assert_eq!(body["exitCode"], json!(101));
        assert_eq!(body["truncated"], json!(false));
    }

    #[test]
    fn expanded_body_has_nothing_for_steps_that_show_everything_inline() {
        // 读文件、用户消息、正文：行内/气泡里已经是全部，点开不该有第二份。
        assert!(expanded_body(&tool(
            "read_file_v2",
            Some("completed"),
            "2026-08-13T00:00:00.000Z"
        ))
        .is_none());
        assert!(expanded_body(&json!({ "type": 1, "createdAt": "t", "text": "你好" })).is_none());
        assert!(
            expanded_body(&json!({ "type": 2, "createdAt": "t", "text": "回复正文" })).is_none()
        );
    }

    #[test]
    fn an_expanded_think_carries_the_full_text_with_the_big_limit() {
        let long = "思".repeat(THINK_LIMIT + 100);
        let body = expanded_body(&think(900, &long, "2026-08-13T00:00:00.000Z")).unwrap();
        assert_eq!(body["kind"], json!("think"));
        // 行内截 400，展开体给到 4000——这一份必须比行内那份长。
        assert_eq!(
            body["text"].as_str().unwrap().chars().count(),
            THINK_LIMIT + 100
        );
        assert_eq!(body["truncated"], json!(false));

        let huge = "思".repeat(BODY_TEXT_LIMIT + 1);
        let body = expanded_body(&think(900, &huge, "2026-08-13T00:00:00.000Z")).unwrap();
        assert_eq!(body["truncated"], json!(true));
    }

    fn step_of(bubble: Value) -> Step {
        digest(&[("b1".into(), bubble)]).steps.remove(0)
    }

    #[test]
    fn a_terminal_step_carries_a_structured_facet() {
        let step = step_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": "cargo test" }),
            json!({ "output": "跑完了\n第二行", "exitCode": 0, "rejected": false }),
        ));
        let facet = step.facet.expect("终端步该有 facet");
        assert_eq!(facet["type"], json!("term"));
        assert_eq!(facet["command"], json!("cargo test"));
        assert_eq!(facet["output"], json!("跑完了"));
        assert_eq!(facet["exitCode"], json!(0));
        assert_eq!(facet["rejected"], json!(false));
    }

    #[test]
    fn a_rejected_command_facet_says_so() {
        let step = step_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": "rm -rf /" }),
            json!({ "rejected": true }),
        ));
        let facet = step.facet.expect("拒绝执行也该有 facet");
        assert_eq!(facet["rejected"], json!(true));
        assert_eq!(facet["output"], json!(""));
        assert!(facet["exitCode"].is_null(), "{facet}");
    }

    #[test]
    fn a_running_command_facet_has_the_command_but_no_output_yet() {
        let mut bubble = tool(
            "run_terminal_command_v2",
            Some("loading"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!(json!({ "command": "cargo test" }).to_string());
        let step = step_of(bubble);
        assert_eq!(step.status.as_deref(), Some("loading"));
        let facet = step.facet.expect("跑着的命令也该有 facet");
        assert_eq!(facet["command"], json!("cargo test"));
        assert_eq!(facet["output"], json!(""));
        assert!(facet["exitCode"].is_null(), "{facet}");
        assert_eq!(facet["rejected"], json!(false));
    }

    #[test]
    fn the_terminal_facet_clips_like_the_inline_detail() {
        let long_cmd = "x".repeat(PARAMS_LIMIT + 20);
        let long_out = format!("{}\n第二行", "y".repeat(RESULT_LIMIT + 20));
        let step = step_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": long_cmd }),
            json!({ "output": long_out, "exitCode": 0 }),
        ));
        let facet = step.facet.expect("长命令也该有 facet");
        let command = facet["command"].as_str().unwrap();
        let output = facet["output"].as_str().unwrap();
        assert!(command.ends_with('…'), "{command}");
        assert!(
            command.chars().count() <= PARAMS_LIMIT + 1,
            "{}",
            command.chars().count()
        );
        assert!(output.ends_with('…'), "{output}");
        assert!(
            output.chars().count() <= RESULT_LIMIT + 1,
            "{}",
            output.chars().count()
        );
        assert!(!output.contains("第二行"), "{output}");
    }

    #[test]
    fn read_edit_delete_steps_carry_a_file_facet() {
        let read = step_of(tool_with(
            "read_file_v2",
            json!({ "targetFile": "src/mirror/model.rs", "offset": 20, "limit": 20 }),
            json!({ "totalLinesInFile": 900 }),
        ));
        let facet = read.facet.expect("读文件该有 facet");
        assert_eq!(facet["type"], json!("file"));
        assert_eq!(facet["op"], json!("read"));
        assert_eq!(facet["path"], json!("mirror/model.rs"));
        assert_eq!(facet["fullPath"], json!("src/mirror/model.rs"));
        assert_eq!(facet["range"], json!("第 21–40 行"));
        assert_eq!(facet["totalLines"], json!(900));

        let edit = step_of(tool_with(
            "edit_file_v2",
            json!({ "relativeWorkspacePath": "C:\\lcc\\workspace\\cursor-box\\src\\gateway-shim\\httpsHook.ts" }),
            Value::Null,
        ));
        let facet = edit.facet.expect("改文件该有 facet");
        assert_eq!(facet["op"], json!("edit"));
        assert_eq!(facet["path"], json!("gateway-shim/httpsHook.ts"));
        assert_eq!(
            facet["fullPath"],
            json!("C:\\lcc\\workspace\\cursor-box\\src\\gateway-shim\\httpsHook.ts")
        );
        assert!(facet["range"].is_null());
        assert!(facet["totalLines"].is_null());

        let deleted = step_of(tool_with(
            "delete_file",
            json!({ "relativeWorkspacePath": "docs/plans/旧计划.md" }),
            Value::Null,
        ));
        let facet = deleted.facet.expect("删文件该有 facet");
        assert_eq!(facet["op"], json!("delete"));
        assert_eq!(facet["path"], json!("plans/旧计划.md"));
        assert_eq!(facet["fullPath"], json!("docs/plans/旧计划.md"));
    }

    #[test]
    fn a_file_tool_without_a_path_has_no_facet() {
        let step = step_of(tool_with("edit_file_v2", json!({}), Value::Null));
        assert!(step.facet.is_none(), "{:?}", step.facet);
    }

    #[test]
    fn diff_preview_marks_the_changed_line() {
        let body = diff_preview("alpha\nkeep\n", "alpha\nchanged\n");
        let lines = body["lines"].as_array().expect("lines");
        let signs: Vec<&str> = lines
            .iter()
            .map(|line| line["t"].as_str().unwrap_or(""))
            .collect();
        assert!(signs.contains(&"-"), "{signs:?}");
        assert!(signs.contains(&"+"), "{signs:?}");
        assert_eq!(body["kind"], json!("diff"));
        assert!(body.get("truncated").is_some());
    }

    #[test]
    fn a_stream_tool_keeps_its_diff_off_the_snapshot() {
        let at = "2026-09-08T10:00:00.000Z";
        let step = step_from_stream(
            &json!({
                "bubbleId": "gtool-1",
                "type": 2,
                "createdAt": at,
                "tool": {
                    "name": "edit_file",
                    "status": "completed",
                    "arg": "src/a.rs",
                    "preview": diff_preview("let a = 1;\n", "let a = 2;\n")
                }
            }),
            at,
        )
        .expect("file step");
        assert_eq!(step.facet.as_ref().unwrap()["bodyKind"], json!("diff"));
        assert_eq!(step.facet.as_ref().unwrap()["fullPath"], json!("src/a.rs"));
        assert!(
            step.preview.as_ref().unwrap()["lines"]
                .as_array()
                .unwrap()
                .len()
                >= 2
        );
        assert!(step.to_json().get("preview").is_none());
        assert_eq!(step.to_json()["facet"]["op"], json!("edit"));
    }

    #[test]
    fn read_lints_carries_a_file_facet() {
        let one = step_of(tool_with(
            "read_lints",
            json!({ "paths": ["src/mirror/model.rs"] }),
            Value::Null,
        ));
        let facet = one.facet.expect("查错该有 facet");
        assert_eq!(facet["type"], json!("file"));
        assert_eq!(facet["op"], json!("lint"));
        assert_eq!(facet["path"], json!("mirror/model.rs"));
        assert_eq!(facet["fullPath"], json!("src/mirror/model.rs"));
        assert!(facet["extra"].is_null(), "{facet}");

        let many = step_of(tool_with(
            "read_lints",
            json!({ "paths": ["a/b.rs", "c/d.rs", "e/f.rs"] }),
            Value::Null,
        ));
        let facet = many.facet.expect("多文件查错该有 facet");
        assert_eq!(facet["path"], json!("a/b.rs"));
        assert_eq!(facet["extra"], json!(3));

        let empty = step_of(tool_with("read_lints", json!({ "paths": [] }), Value::Null));
        assert!(empty.facet.is_none(), "{:?}", empty.facet);
    }

    #[test]
    fn search_steps_carry_a_search_facet() {
        let grep = step_of(tool_with(
            "ripgrep_raw_search",
            json!({ "pattern": "lingerChatMirror", "path": "C:\\lcc\\workspace\\empty\\linger\\frontend\\assets" }),
            json!({ "error": "timed out" }),
        ));
        let facet = grep.facet.expect("grep 该有 facet");
        assert_eq!(facet["type"], json!("search"));
        assert_eq!(facet["op"], json!("grep"));
        assert_eq!(facet["pattern"], json!("lingerChatMirror"));
        assert_eq!(facet["scope"], json!("frontend/assets"));
        assert_eq!(facet["error"], json!("timed out"));

        let glob = step_of(tool_with(
            "glob_file_search",
            json!({ "globPattern": "*.mjs", "targetDirectory": "C:\\lcc\\workspace\\cursor-box" }),
            json!({ "directories": [{ "absPath": "C:\\lcc", "files": [], "totalFiles": 7 }] }),
        ));
        let facet = glob.facet.expect("glob 该有 facet");
        assert_eq!(facet["op"], json!("glob"));
        assert_eq!(facet["hits"], json!(7));
        assert!(facet["error"].is_null());
    }

    #[test]
    fn tools_without_a_dedicated_component_have_no_facet() {
        assert!(step_of(tool_with(
            "todo_write",
            json!({ "todos": [{ "id": "a" }] }),
            Value::Null
        ))
        .facet
        .is_none());
        assert!(step_of(tool_with(
            "web_search",
            json!({ "searchTerm": "rust" }),
            Value::Null
        ))
        .facet
        .is_none());
        assert!(step_of(tool_with(
            "mcp-linger-wait_for_user_input",
            json!({ "tools": [] }),
            Value::Null
        ))
        .facet
        .is_none());
        assert!(
            step_of(tool_with("brand_new_tool", json!({ "x": 1 }), Value::Null))
                .facet
                .is_none()
        );

        let thought = step_of(think(900, "先看看", "2026-08-13T00:00:00.000Z"));
        assert!(thought.facet.is_none());
        let text = step_of(json!({
            "type": 2, "createdAt": "2026-08-13T00:00:00.000Z", "text": "改好了"
        }));
        assert!(text.facet.is_none());
        let user = step_of(json!({
            "type": 1, "createdAt": "2026-08-13T00:00:00.000Z", "text": "你好"
        }));
        assert!(user.facet.is_none());
    }

    #[test]
    fn the_step_json_carries_the_facet() {
        let step = step_of(tool_with(
            "run_terminal_command_v2",
            json!({ "command": "cargo test" }),
            json!({ "output": "ok", "exitCode": 0 }),
        ));
        assert_eq!(step.to_json()["facet"]["type"], json!("term"));
    }

    #[test]
    fn a_streamed_terminal_step_carries_a_term_facet() {
        let step = step_from_stream(
            &json!({
                "bubbleId": "x1", "type": 2, "text": "", "thinking": "",
                "tool": {
                    "name": "run_terminal_command_v2",
                    "status": "loading",
                    "arg": "npx vitest run a.ts"
                },
                "toolResult": "第一行\n第二行"
            }),
            "2026-09-08T09:00:00.000Z",
        )
        .expect("流里的终端步");
        let facet = step.facet.expect("内存流终端步该带 facet");
        assert_eq!(facet["type"], json!("term"));
        assert_eq!(facet["command"], json!("npx vitest run a.ts"));
        assert_eq!(facet["output"], json!("第一行"));
        assert!(facet["exitCode"].is_null());
        assert_eq!(facet["rejected"], json!(false));
    }

    #[test]
    fn a_streamed_file_step_carries_full_path() {
        let step = step_from_stream(
            &json!({
                "bubbleId": "xf1", "type": 2, "text": "", "thinking": "",
                "tool": {
                    "name": "read_file_v2",
                    "status": "completed",
                    "arg": "C:/lcc/workspace/empty/linger/src/mirror/model.rs"
                },
                "toolResult": ""
            }),
            "2026-09-10T09:00:00.000Z",
        )
        .expect("流里的读文件步");
        let facet = step.facet.expect("内存流文件步该带 facet");
        assert_eq!(facet["type"], json!("file"));
        assert_eq!(facet["op"], json!("read"));
        assert_eq!(facet["path"], json!("mirror/model.rs"));
        assert_eq!(
            facet["fullPath"],
            json!("C:/lcc/workspace/empty/linger/src/mirror/model.rs")
        );
    }
}
