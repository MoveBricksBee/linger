//! 通知正文的 Markdown → 纯文本。
//!
//! 「回复到了」的载荷（`bridge::reply_notice_from_store`）直接取 agent 回复的原文，而那是 Markdown：
//! 右下角弹框与手机锁屏推送里就会出现 `## 标题`、`**加粗**`、`- 列表` 这些记号。通知只该是一句读得通的话，
//! 所以在拼载荷之前先过这里一遍。
//!
//! 手写逐行 + 逐字符扫描，不引 regex crate。规则**偏保守**：漏删一个记号的代价是多一个符号，
//! 误删的代价是吃掉正文，所以拿不准的一律不动（`2 * 3`、`snake_case`、`a < b` 都要原样）。
//! 不是完整的 CommonMark，只覆盖 agent 回复里常见的写法。方案见
//! `docs/plans/2026-09-08-reply-notice-plain-text.md`。

/// Markdown 原文 → 纯文本（多行原样保留，调用方按需再压成一行）。
pub fn markdown_to_plain(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if is_fence(trimmed) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            // 代码本身留着：它多半就是用户想看的那句命令或那段输出。
            out.push(line.to_string());
            continue;
        }
        let unquoted = strip_blockquote(trimmed);
        if unquoted.is_empty() {
            out.push(String::new());
            continue;
        }
        if is_rule_or_table_separator(unquoted) {
            continue;
        }
        let headless = strip_heading(unquoted);
        let listed = replace_list_marker(headless);
        // 表格行的竖线换成空格；正文里偶尔出现的 `|` 也只是变成空格，不丢字。
        let piped = listed.replace('|', " ");
        out.push(strip_inline(&piped));
    }
    out.join("\n")
}

fn is_fence(t: &str) -> bool {
    t.starts_with("```") || t.starts_with("~~~")
}

/// 去掉行首的 `>`（可叠，如 `> > 引用`）。
fn strip_blockquote(mut t: &str) -> &str {
    loop {
        match t.strip_prefix('>') {
            Some(rest) => t = rest.trim_start(),
            None => return t,
        }
    }
}

/// 分隔线（`---` / `***` / `___`，允许夹空格）或表格分隔行（`|---|:--:|`）。
fn is_rule_or_table_separator(t: &str) -> bool {
    let compact: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() >= 3 {
        for marker in ['-', '*', '_'] {
            if compact.chars().all(|c| c == marker) {
                return true;
            }
        }
    }
    compact.contains('|')
        && compact.contains('-')
        && compact.chars().all(|c| matches!(c, '|' | '-' | ':'))
}

/// `## 标题 ##` → `标题`。`#hashtag`（井号后没有空格）不是标题，不动。
fn strip_heading(t: &str) -> &str {
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return t;
    }
    let rest = &t[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return t;
    }
    let rest = rest.trim();
    // 结尾的 `###` 是可选的闭合记号，前面得有空格才算。
    let without_tail = rest.trim_end_matches('#');
    if without_tail.len() != rest.len() && (without_tail.is_empty() || without_tail.ends_with(' '))
    {
        return without_tail.trim_end();
    }
    rest
}

/// `- 项` / `* 项` / `+ 项` → `· 项`；任务列表的 `[ ]` / `[x]` 一并吃掉。有序列表 `1. 项` 原样保留。
fn replace_list_marker(t: &str) -> String {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(marker) {
            let rest = rest.trim_start();
            let rest = ["[ ] ", "[x] ", "[X] "]
                .iter()
                .find_map(|box_| rest.strip_prefix(box_))
                .unwrap_or(rest);
            return format!("· {rest}");
        }
    }
    t.to_string()
}

/// 行内记号：转义、图片、链接、自动链接 / HTML 标签、反引号、`**` `__` `~~`、成对的 `*` / `_`。
fn strip_inline(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    // 成对强调的右半边在扫到左半边时就定下来了，记在这里，扫到时跳过。
    let mut skip = vec![false; n];
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < n {
        if skip[i] {
            i += 1;
            continue;
        }
        let c = chars[i];
        match c {
            '\\' if i + 1 < n && chars[i + 1].is_ascii_punctuation() => {
                out.push(chars[i + 1]);
                i += 2;
            }
            '!' if i + 1 < n && chars[i + 1] == '[' => match link_parts(&chars, i + 1) {
                Some((label, end)) => {
                    out.push_str(&strip_inline(&label));
                    i = end;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            '[' => match link_parts(&chars, i) {
                Some((label, end)) => {
                    out.push_str(&strip_inline(&label));
                    i = end;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            '<' => match angle_span(&chars, i) {
                Some((inner, end)) => {
                    if inner.contains("://") {
                        out.push_str(&inner);
                    } else if inner
                        .trim_end_matches('/')
                        .trim()
                        .eq_ignore_ascii_case("br")
                    {
                        out.push(' ');
                    }
                    i = end;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            '`' => i += 1,
            '*' | '_' | '~' if i + 1 < n && chars[i + 1] == c => {
                // `**` / `__` / `~~`：成对与否都直接去掉——它们在正文里没有别的正当用途。
                i += 2;
            }
            '*' | '_' => {
                match emphasis_close(&chars, i) {
                    Some(j) => {
                        skip[j] = true;
                    }
                    None => out.push(c),
                }
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 从 `[` 开始认一个链接：`[文字](目标)` 或 `[文字][id]`。返回（文字，结束下标）。
/// 不成形（没有 `]`、后面不是 `(` / `[`）就返回 None，把 `[` 当普通字符。
fn link_parts(chars: &[char], open: usize) -> Option<(String, usize)> {
    debug_assert_eq!(chars[open], '[');
    let mut depth = 0usize;
    let mut close = None;
    for (k, c) in chars.iter().enumerate().skip(open) {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(k);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close = close?;
    let label: String = chars[open + 1..close].iter().collect();
    let next = *chars.get(close + 1)?;
    let (opener, closer) = match next {
        '(' => ('(', ')'),
        '[' => ('[', ']'),
        _ => return None,
    };
    let mut depth = 0usize;
    for (k, c) in chars.iter().enumerate().skip(close + 1) {
        if *c == opener {
            depth += 1;
        } else if *c == closer {
            depth -= 1;
            if depth == 0 {
                return Some((label, k + 1));
            }
        } else if *c == '\n' {
            return None;
        }
    }
    None
}

/// `<…>`：只认「像标签 / 自动链接」的——`<` 后紧跟字母、`/` 或带 `://`，且同一行内有 `>`。
/// `a < b` 这种比较不动。返回（内容，结束下标）。
fn angle_span(chars: &[char], open: usize) -> Option<(String, usize)> {
    let first = *chars.get(open + 1)?;
    if !(first.is_ascii_alphabetic() || first == '/') {
        return None;
    }
    let close = chars
        .iter()
        .enumerate()
        .skip(open + 1)
        .find(|(_, c)| **c == '>' || **c == '\n')
        .filter(|(_, c)| **c == '>')
        .map(|(k, _)| k)?;
    let inner: String = chars[open + 1..close].iter().collect();
    // 标签名 / 自动链接里不会有空格夹在头一个词里；`a <b c` 这种半截东西不当标签。
    let head = inner.split_whitespace().next().unwrap_or("");
    if head.is_empty()
        || !(head.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '/' | ':' | '.' | '-' | '_' | '?' | '=' | '&' | '#' | '%' | '+' | '@' | '~'
                )
        }))
    {
        return None;
    }
    Some((inner, close + 1))
}

/// 单个 `*` / `_` 是不是一段强调的左半边：紧贴文字，并且同一行里能找到一个同样紧贴文字的右半边。
/// 找到就返回右半边下标。照 CommonMark 的区别：`*` 允许嵌在词中间（`foo*bar*baz` 是强调），
/// `_` 不允许（`snake_case_name` 不是）——所以 `_` 两头还要求不挨着字母数字。
/// `2 * 3`、`SELECT * FROM`（星号后是空格）过不了「紧贴文字」这关，原样保留。
fn emphasis_close(chars: &[char], open: usize) -> Option<usize> {
    let marker = chars[open];
    let next = *chars.get(open + 1)?;
    if next.is_whitespace() || next == marker {
        return None;
    }
    let intraword_forbidden = marker == '_';
    if intraword_forbidden && open > 0 && chars[open - 1].is_alphanumeric() {
        return None;
    }
    let mut k = open + 1;
    while k < chars.len() {
        let c = chars[k];
        if c == '\n' {
            return None;
        }
        if c == marker && !chars[k - 1].is_whitespace() {
            let after = chars.get(k + 1);
            let closes = match after {
                None => true,
                Some(a) if *a == marker => false,
                Some(a) => !intraword_forbidden || !a.is_alphanumeric(),
            };
            if closes {
                return Some(k);
            }
        }
        k += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 与 `bridge::one_line` 同样的压行，测出来的才是通知里最终那句话。
    fn flat(text: &str) -> String {
        markdown_to_plain(text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn headings_bold_and_list_markers_read_as_a_sentence() {
        // 用户截图里那段原文。
        let md = "## 真浏览器扫码授权已上线，需要你扫一次做验证\n\n**已完成**\n- 服务器 Docker 26.1.4 + Playwright 镜像（2.34 GB）就位，容器内可用\n- 第二项";
        assert_eq!(
            flat(md),
            "真浏览器扫码授权已上线，需要你扫一次做验证 已完成 · 服务器 Docker 26.1.4 + Playwright 镜像（2.34 GB）就位，容器内可用 · 第二项"
        );
        assert_eq!(flat("# 一级 #\n### 三级 ###"), "一级 三级");
        assert_eq!(flat("#hashtag 不是标题"), "#hashtag 不是标题");
        assert_eq!(
            flat("1. 第一步\n2. 第二步"),
            "1. 第一步 2. 第二步",
            "有序列表原样"
        );
        assert_eq!(
            flat("- [ ] 待办\n- [x] 已办\n* 星号项\n+ 加号项"),
            "· 待办 · 已办 · 星号项 · 加号项"
        );
    }

    #[test]
    fn links_images_code_and_quotes_keep_only_the_words() {
        assert_eq!(flat("看[文档](https://example.com/a?b=1)吧"), "看文档吧");
        assert_eq!(
            flat("参考[文档][1]。\n\n[1]: https://x"),
            "参考文档。 [1]: https://x"
        );
        assert_eq!(flat("![截图](shot.png) 如上"), "截图 如上");
        assert_eq!(
            flat("跑 `cargo test -p linger` 全绿"),
            "跑 cargo test -p linger 全绿"
        );
        assert_eq!(
            flat("先看：\n```bash\ncargo build\n```\n完了"),
            "先看： cargo build 完了",
            "围栏行没了，代码留着"
        );
        assert_eq!(flat("> 引用\n> > 再引"), "引用 再引");
        assert_eq!(flat("地址 <https://a.b/c> 在此"), "地址 https://a.b/c 在此");
        assert_eq!(
            flat(r"星号\*不是强调\*，井号\# 也不是"),
            "星号*不是强调*，井号# 也不是"
        );
    }

    #[test]
    fn emphasis_is_only_stripped_when_it_really_wraps_a_word() {
        assert_eq!(flat("这里*强调*一下"), "这里强调一下", "星号允许嵌在词中间");
        assert_eq!(flat("用 _下划线_ 强调"), "用 下划线 强调");
        assert_eq!(
            flat("这里_不算_强调"),
            "这里_不算_强调",
            "下划线嵌在词中间不是强调（CommonMark 同此）"
        );
        assert_eq!(flat("**粗** 与 __也粗__ 与 ~~删~~"), "粗 与 也粗 与 删");
        assert_eq!(flat("2 * 3 = 6"), "2 * 3 = 6", "算式里的星号不动");
        assert_eq!(flat("a * b * c"), "a * b * c");
        // 左半边后面是空格就不是强调——哪怕后面有一个紧贴文字的星号也不能配成对。
        assert_eq!(flat("5 * 2*3 = 30"), "5 * 2*3 = 30");
        assert_eq!(
            flat("snake_case_name 与 __init__"),
            "snake_case_name 与 init"
        );
        assert_eq!(flat("SELECT * FROM t"), "SELECT * FROM t");
        assert_eq!(flat("孤零零的 * 星号"), "孤零零的 * 星号");
    }

    #[test]
    fn rules_tables_and_html_tags_disappear_but_comparisons_stay() {
        assert_eq!(flat("上\n---\n下\n***\n再\n_ _ _\n完"), "上 下 再 完");
        assert_eq!(flat("| 列 | 值 |\n|---|:--:|\n| a | b |"), "列 值 a b");
        assert_eq!(flat("第一行<br>第二行<br/>第三行"), "第一行 第二行 第三行");
        assert_eq!(
            flat("<details><summary>展开</summary>内容</details>"),
            "展开内容"
        );
        assert_eq!(
            flat("若 a < b 且 b > c"),
            "若 a < b 且 b > c",
            "比较符不是标签"
        );
        assert_eq!(
            flat("泛型 Vec<u8> 与 <T>"),
            "泛型 Vec 与",
            "像标签的东西按标签处理——已知代价，正文里极少见"
        );
    }

    #[test]
    fn plain_text_passes_through_unchanged() {
        let zh = "已经改好了，请看。登录页的表单校验和错误提示都按你说的调过了。";
        assert_eq!(markdown_to_plain(zh), zh);
        let en = "Done: 3 files changed, tests pass (12/12). Ping me if anything looks off.";
        assert_eq!(markdown_to_plain(en), en);
        assert_eq!(markdown_to_plain(""), "");
        assert_eq!(flat("价格 $5 - $8，约 60%"), "价格 $5 - $8，约 60%");
    }
}
