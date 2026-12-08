//! Cursor 的「HTTP Compatibility Mode」：读当前档位、切档位。
//!
//! Cursor 把这一档存成两枚布尔（设置页 Network → HTTP Compatibility Mode 就是这两枚的组合，
//! 见 workbench 里那段 `label:"HTTP Compatibility Mode"` 的 `onChange`）：
//!
//! | 档位     | `disableHttp2` | `disableHttp1SSE` |
//! |----------|----------------|-------------------|
//! | HTTP/2   | false          | false             |
//! | HTTP/1.1 | true           | false             |
//! | HTTP/1.0 | true           | true              |
//!
//! 两枚都是**用户级设置**（`%APPDATA%/Cursor/User/settings.json`），不是每个窗口一份，
//! 所以面板上每个窗口读到的必然是同一个值。
//!
//! 为什么不让会话补丁去报：hook 手里只有 composer 那几个 service，够不着
//! configurationService；linger 那版的 `switchNetworkType` 干脆只是弹出设置页让用户自己点，
//! 于是两代 hook 报的 `networkType` 都是 null，面板那一栏从来没活过。直接读写
//! settings.json 与设置页写的是同一个地方，Cursor 监听该文件、改完即时生效，不用重启。
//!
//! 已知边界：只认默认配置档（`User/settings.json`）。用户若开了 VS Code 的
//! Profiles，活动档的覆盖值读不到——那要先知道当前窗口挂在哪个 profile 上，
//! 而窗口这一侧现在报不上来。

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const HTTP_2: &str = "HTTP/2";
pub const HTTP_1_1: &str = "HTTP/1.1";
pub const HTTP_1_0: &str = "HTTP/1.0";

const KEY_DISABLE_HTTP2: &str = "cursor.general.disableHttp2";
const KEY_DISABLE_HTTP1_SSE: &str = "cursor.general.disableHttp1SSE";

/// 心跳每 2 秒一拍、每个窗口一拍，读盘要走缓存。
const CACHE_TTL: Duration = Duration::from_secs(3);

static CACHE: Mutex<Option<(Instant, NetworkMode)>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkMode {
    pub network_type: String,
    pub disable_http2: bool,
    pub disable_http1_sse: bool,
}

/// Cursor 的用户设置。与 `mirror::store` 定位全局库同一套规则。
pub fn settings_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
    }?;
    Some(base.join("Cursor").join("User").join("settings.json"))
}

/// 当前档位。settings.json 不存在或没写这两个键都算「默认」——Cursor 的默认就是 HTTP/2。
pub fn read_mode() -> Result<NetworkMode, String> {
    let path = settings_path().ok_or_else(|| "定位不到 Cursor 用户设置目录".to_string())?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("读 {} 失败: {e}", path.display())),
    };
    Ok(mode_of_text(&text))
}

/// 心跳用的读法：TTL 内直接给上一次的结果，切档时由 [`write_mode`] 顺手刷新，
/// 所以用户点完档位不用等 TTL 过期才在面板上看到。
pub fn cached_mode() -> Option<NetworkMode> {
    if let Some((at, mode)) = CACHE.lock().unwrap().as_ref() {
        if at.elapsed() < CACHE_TTL {
            return Some(mode.clone());
        }
    }
    let mode = read_mode().ok()?;
    *CACHE.lock().unwrap() = Some((Instant::now(), mode.clone()));
    Some(mode)
}

/// 切档：把两枚开关按目标档位写回 settings.json。
///
/// 逐键就地改写，而不是反序列化再整篇写回——settings.json 是 JSONC，用户的注释、
/// 键序与缩进都得原样留着。
pub fn write_mode(network_type: &str) -> Result<NetworkMode, String> {
    let (disable_http2, disable_http1_sse) =
        flags_of(network_type).ok_or_else(|| format!("不认识的网络档位: {network_type}"))?;
    let path = settings_path().ok_or_else(|| "定位不到 Cursor 用户设置目录".to_string())?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}\n".to_string(),
        Err(e) => return Err(format!("读 {} 失败: {e}", path.display())),
    };

    let mut patched = upsert_bool(&text, KEY_DISABLE_HTTP2, disable_http2)?;
    patched = upsert_bool(&patched, KEY_DISABLE_HTTP1_SSE, disable_http1_sse)?;

    if patched != text {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建 {} 失败: {e}", dir.display()))?;
        }
        // 先写临时文件再改名：settings.json 中途被截断，Cursor 会当成一份坏设置。
        let tmp = path.with_extension("json.linger.tmp");
        std::fs::write(&tmp, &patched).map_err(|e| format!("写 {} 失败: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("替换 {} 失败: {e}", path.display()))?;
    }

    let mode = mode_of(disable_http2, disable_http1_sse);
    *CACHE.lock().unwrap() = Some((Instant::now(), mode.clone()));
    Ok(mode)
}

fn mode_of(disable_http2: bool, disable_http1_sse: bool) -> NetworkMode {
    let network_type = if !disable_http2 {
        HTTP_2
    } else if disable_http1_sse {
        HTTP_1_0
    } else {
        HTTP_1_1
    };
    NetworkMode {
        network_type: network_type.to_string(),
        disable_http2,
        disable_http1_sse,
    }
}

fn mode_of_text(text: &str) -> NetworkMode {
    mode_of(
        read_bool(text, KEY_DISABLE_HTTP2).unwrap_or(false),
        read_bool(text, KEY_DISABLE_HTTP1_SSE).unwrap_or(false),
    )
}

fn flags_of(network_type: &str) -> Option<(bool, bool)> {
    match network_type {
        HTTP_2 | "2" | "2.0" => Some((false, false)),
        HTTP_1_1 | "1.1" => Some((true, false)),
        HTTP_1_0 | "1.0" => Some((true, true)),
        _ => None,
    }
}

/// `"<key>": <true|false>` 的值。找不到键、值不是布尔都回 `None`。
fn read_bool(text: &str, key: &str) -> Option<bool> {
    let value = &text[value_span(text, key)?];
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// 改掉已有键的值；键不存在就插在最外层 `{` 之后。其余字节一个不动。
fn upsert_bool(text: &str, key: &str, value: bool) -> Result<String, String> {
    let literal = if value { "true" } else { "false" };
    if let Some(span) = value_span(text, key) {
        let mut out = String::with_capacity(text.len() + 8);
        out.push_str(&text[..span.start]);
        out.push_str(literal);
        out.push_str(&text[span.end..]);
        return Ok(out);
    }

    let brace = text
        .find('{')
        .ok_or_else(|| "settings.json 里找不到最外层的 {".to_string())?;
    let rest = &text[brace + 1..];
    // 空对象后面直接跟 `}`，补一个逗号反而写出 `{"k": v,}`。
    let separator = if rest.trim_start().starts_with('}') {
        ""
    } else {
        ","
    };
    let mut out = String::with_capacity(text.len() + key.len() + 16);
    out.push_str(&text[..=brace]);
    out.push_str(&format!("\n  \"{key}\": {literal}{separator}"));
    out.push_str(rest);
    Ok(out)
}

/// `"<key>"` 那条目的**值**在原文里的字节范围。
///
/// 只认最外层没被注释掉的那一条：JSONC 允许 `//` 与 `/* */`，注释里出现同名键
/// （用户把旧值注释掉了是常见写法）不能当数。
///
/// 冒号必须**紧跟**在键后面（中间只许空白）。放宽成「后面某处有冒号」的话，
/// 一条 `"note": "cursor.general.disableHttp2"` 会一路找到下一个键的冒号，
/// 于是切档时把**别人的值**改成 true——用户的 settings.json 就这么被改坏了。
fn value_span(text: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let quoted = format!("\"{key}\"");
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(&quoted) {
        let at = from + rel;
        from = at + quoted.len();
        if in_comment(text, at) {
            continue;
        }
        let after = &text[from..];
        let after_key = after.trim_start();
        if !after_key.starts_with(':') {
            continue;
        }
        let value_start = text.len() - after_key.len() + 1;
        let trimmed = text[value_start..].trim_start();
        let start = text.len() - trimmed.len();
        let end = start
            + trimmed
                .find(|c: char| c == ',' || c == '}' || c.is_whitespace())
                .unwrap_or(trimmed.len());
        return Some(start..end);
    }
    None
}

/// `at` 这个位置是不是落在注释里。逐字符扫，顺带跳过字符串字面量，
/// 免得 `"http://x"` 里的 `//` 把后面全当成注释。
fn in_comment(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;
    while i < bytes.len() && i <= at {
        match bytes[i] {
            b'\\' if in_string => i += 1,
            b'"' => in_string = !in_string,
            b'/' if !in_string && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                let end = text[i..].find('\n').map(|n| i + n).unwrap_or(bytes.len());
                if at < end {
                    return true;
                }
                i = end;
            }
            b'/' if !in_string && i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                let end = text[i + 2..]
                    .find("*/")
                    .map(|n| i + 2 + n + 2)
                    .unwrap_or(bytes.len());
                if at < end {
                    return true;
                }
                i = end - 1;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_rungs_map_onto_cursors_two_switches() {
        assert_eq!(mode_of(false, false).network_type, HTTP_2);
        assert_eq!(mode_of(true, false).network_type, HTTP_1_1);
        assert_eq!(mode_of(true, true).network_type, HTTP_1_0);
        // disableHttp2=false 时 disableHttp1SSE 是什么都不影响档位，Cursor 自己也这么判。
        assert_eq!(mode_of(false, true).network_type, HTTP_2);

        assert_eq!(flags_of(HTTP_2), Some((false, false)));
        assert_eq!(flags_of("1.1"), Some((true, false)));
        assert_eq!(flags_of("1.0"), Some((true, true)));
        assert_eq!(flags_of("HTTP/3"), None);
    }

    #[test]
    fn a_settings_file_without_the_keys_reads_as_the_default_rung() {
        assert_eq!(mode_of_text("{}").network_type, HTTP_2);
        assert_eq!(mode_of_text("").network_type, HTTP_2);
        assert_eq!(
            mode_of_text(r#"{ "cursor.general.disableHttp2": true }"#).network_type,
            HTTP_1_1
        );
    }

    /// settings.json 是 JSONC，注释掉的旧值不能当数——否则用户注释掉一行
    /// `// "cursor.general.disableHttp2": true`，面板就报了个根本没生效的档位。
    #[test]
    fn commented_out_keys_do_not_count() {
        let text = r#"{
  // "cursor.general.disableHttp2": true,
  /* "cursor.general.disableHttp1SSE": true, */
  "editor.fontSize": 13
}"#;
        assert_eq!(read_bool(text, KEY_DISABLE_HTTP2), None);
        assert_eq!(read_bool(text, KEY_DISABLE_HTTP1_SSE), None);
        assert_eq!(mode_of_text(text).network_type, HTTP_2);
    }

    /// 用户的注释、键序、缩进都得原样留着：这份文件是他手写的。
    #[test]
    fn switching_rungs_only_touches_the_two_values() {
        let text = "{\n  // 别自动更新\n  \"update.mode\": \"none\",\n  \"cursor.general.disableHttp2\": false\n\n}\n";
        let patched = upsert_bool(text, KEY_DISABLE_HTTP2, true).unwrap();
        let patched = upsert_bool(&patched, KEY_DISABLE_HTTP1_SSE, true).unwrap();

        assert!(patched.contains("// 别自动更新"));
        assert!(patched.contains("\"update.mode\": \"none\""));
        assert!(patched.contains("\"cursor.general.disableHttp2\": true"));
        assert_eq!(mode_of_text(&patched).network_type, HTTP_1_0);

        // 切回去要能还原成一模一样的文本，不能每切一次就多攒一行。
        let back = upsert_bool(&patched, KEY_DISABLE_HTTP2, false).unwrap();
        let back = upsert_bool(&back, KEY_DISABLE_HTTP1_SSE, false).unwrap();
        assert_eq!(mode_of_text(&back).network_type, HTTP_2);
        assert_eq!(back.matches(KEY_DISABLE_HTTP1_SSE).count(), 1);
    }

    /// 打真机的验收：上面那些用例喂的都是我自己造的文本，Cursor 换个写法它们照样全绿。
    /// 这条对着**本机真实的 settings.json** 走一遍切档，确认写出来的东西 Cursor 认得。
    ///
    /// 会写用户的设置，所以双重门禁 + 无论断言成不成都先把原字节写回去。
    /// 切一圈回来文件不会与原文逐字节相同（`disableHttp1SSE` 是新插进去的），
    /// 所以比的是档位而不是字节；字节由最后那次显式还原负责。
    ///
    /// 跑法：`LINGER_REAL_CURSOR_ACCEPT=1 cargo test -p linger --bin linger real_cursor_settings -- --ignored --nocapture`
    #[test]
    #[ignore = "写本机真实的 Cursor settings.json；需 LINGER_REAL_CURSOR_ACCEPT=1"]
    fn real_cursor_settings_take_a_rung_switch_and_come_back() {
        if std::env::var("LINGER_REAL_CURSOR_ACCEPT").ok().as_deref() != Some("1") {
            eprintln!("[real-accept] skipped (set LINGER_REAL_CURSOR_ACCEPT=1 to run)");
            return;
        }
        let path = settings_path().expect("定位得到 settings.json");
        let before = std::fs::read(&path).expect("读得到原文件");
        let before_mode = mode_of_text(&String::from_utf8_lossy(&before));
        eprintln!("[real-accept] 原档位 {}", before_mode.network_type);

        // 断言一律推迟到还原之后：中途 panic 会把用户的 Cursor 留在改过的档位上。
        let to_1_1 = write_mode(HTTP_1_1);
        let text_1_1 = std::fs::read_to_string(&path).unwrap_or_default();
        let to_1_0 = write_mode(HTTP_1_0);
        let text_1_0 = std::fs::read_to_string(&path).unwrap_or_default();
        let restored = write_mode(&before_mode.network_type);
        let text_back = std::fs::read_to_string(&path).unwrap_or_default();
        std::fs::write(&path, &before).expect("原字节写得回去");

        eprintln!("[real-accept] 切 1.1 之后的文件：\n{text_1_1}");
        assert_eq!(to_1_1.expect("切 1.1").network_type, HTTP_1_1);
        assert_eq!(mode_of_text(&text_1_1).network_type, HTTP_1_1);
        assert_eq!(to_1_0.expect("切 1.0").network_type, HTTP_1_0);
        assert_eq!(mode_of_text(&text_1_0).network_type, HTTP_1_0);
        assert_eq!(
            restored.expect("切回去").network_type,
            before_mode.network_type
        );
        assert_eq!(mode_of_text(&text_back), before_mode);
        // 用户手写的那些键一个都不能丢。
        let original = String::from_utf8_lossy(&before).to_string();
        for line in original.lines().filter(|l| l.contains("\": ")) {
            let key = line.trim().split('"').nth(1).unwrap_or_default();
            if key.is_empty() || key == KEY_DISABLE_HTTP2 || key == KEY_DISABLE_HTTP1_SSE {
                continue;
            }
            assert!(text_1_1.contains(key), "切档把 {key} 弄丢了");
        }
    }

    /// 键名出现在**别人的值**里时不能当成一条设置。
    ///
    /// 早先的写法是「键后面某处有冒号就算」，于是这份 settings.json 会让切档去改
    /// `editor.fontSize` 的 13——把用户的设置改坏，而且他多半查不出是谁干的。
    #[test]
    fn the_key_appearing_inside_someone_elses_value_is_not_a_setting() {
        let text =
            "{\n  \"note\": \"cursor.general.disableHttp2\",\n  \"editor.fontSize\": 13\n}\n";
        assert_eq!(read_bool(text, KEY_DISABLE_HTTP2), None);

        let patched = upsert_bool(text, KEY_DISABLE_HTTP2, true).unwrap();
        assert!(patched.contains("\"editor.fontSize\": 13"), "{patched}");
        let parsed: serde_json::Value = serde_json::from_str(&patched).expect("仍是合法 JSON");
        assert_eq!(parsed[KEY_DISABLE_HTTP2], true);
        assert_eq!(parsed["editor.fontSize"], 13);
        assert_eq!(parsed["note"], KEY_DISABLE_HTTP2);
    }

    #[test]
    fn a_missing_key_is_inserted_into_valid_json() {
        for text in ["{}", "{\n}\n", "{\n  \"editor.fontSize\": 13\n}\n"] {
            let patched = upsert_bool(text, KEY_DISABLE_HTTP2, true).unwrap();
            let parsed: serde_json::Value =
                serde_json::from_str(&patched).unwrap_or_else(|e| panic!("{patched:?}: {e}"));
            assert_eq!(parsed[KEY_DISABLE_HTTP2], true);
        }
    }
}
