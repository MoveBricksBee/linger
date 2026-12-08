//! 系统标题栏染色。
//!
//! Windows 主窗口已融合为单行工具栏（`window_chrome.rs`），下面的 DWM 配色仍用于
//! 外框和原生弹窗。历史上窗口带原生标题栏，Windows 11 默认
//! 让标题栏跟随系统的「应用模式」。系统是浅色时，深色主题的应用顶上会顶着一条白栏，
//! 和紧挨其下的应用顶栏割裂开。
//!
//! 主题表里 `--linger-ui-titlebar-bg` 这个 token 本来就是给标题栏备的（`aurora` 是 `#0d1228`，
//! 就是应用顶栏那一片的颜色），只是一直没有消费方。这里把它交给 DWM，两条栏就连成一片。
//!
//! ## 为什么颜色要在 Rust 侧再写一遍
//!
//! 真身在前端 `frontend/assets/colorTheme-CIeXqpaX.js`（混淆产物，运行时才解得出）。但窗口
//! 显示在 JS 跑起来之前，等前端上报颜色的话启动会白闪一下。所以这里必须自带一份，代价是
//! **改主题色时两边都要改**。
//!
//! 下表的取值是打桩 `document` / `localStorage` 后 import 那个模块、逐主题调 `r(id)` 与
//! `s(id)` 导出来的，不是照着设计稿抄的。

use serde_json::Value;
use tauri::WebviewWindow;

use super::Payload;

/// 一个主题落在标题栏上的三个取值。
struct Caption {
    /// 与前端主题 id 逐字一致，大小写敏感。
    id: &'static str,
    /// 标题栏底色，取自该主题的 `--linger-ui-titlebar-bg`。
    bg: u32,
    /// 标题文字色，取自该主题的 `--linger-ui-text`。
    fg: u32,
    /// 深色主题。决定最小化 / 最大化 / 关闭三个按钮的图标用浅色还是深色画——
    /// 这一项由 DWM 自己管，`fg` 管不到它。
    dark: bool,
}

/// `#RRGGBB` → `COLORREF`。DWM 收的是 `0x00BBGGRR`，字节序和写 CSS 时反着来，
/// 所以表里一律写成 `rgb(0xRRGGBB)` 的样子，好和前端色值肉眼对照。
const fn rgb(hex: u32) -> u32 {
    ((hex & 0xff) << 16) | (hex & 0xff00) | ((hex >> 16) & 0xff)
}

const CAPTIONS: &[Caption] = &[
    // 星海靛青
    Caption {
        id: "indigoCyan",
        bg: rgb(0x020617),
        fg: rgb(0xeef2ff),
        dark: true,
    },
    // 雾杉绿
    Caption {
        id: "sageMist",
        bg: rgb(0xf7faf6),
        fg: rgb(0x14231d),
        dark: false,
    },
    // 极光紫
    Caption {
        id: "aurora",
        bg: rgb(0x0d1228),
        fg: rgb(0xeef1ff),
        dark: true,
    },
    // 晨光浅色。也是下面 `FALLBACK_ID` 指向的那一个。
    Caption {
        id: "daylight",
        bg: rgb(0xf6f8fb),
        fg: rgb(0x142033),
        dark: false,
    },
    // 石墨蓝
    Caption {
        id: "graphite",
        bg: rgb(0x15191f),
        fg: rgb(0xe8edf4),
        dark: true,
    },
    // 曜石黑金
    Caption {
        id: "blackGold",
        bg: rgb(0x020b13),
        fg: rgb(0xf5f1e6),
        dark: true,
    },
    // Flux 霓绿
    Caption {
        id: "cyberpunk",
        bg: rgb(0x0a0b0d),
        fg: rgb(0xf5f9fe),
        dark: true,
    },
];

/// 认不出的 id 落到哪。
///
/// 必须和前端归一化函数一致，否则两边会各画各的。前端把**任何**不在表里的值都归到
/// `daylight`，其中就包括 `Settings::default()` 的 `"dark"`——那是个历史遗留的默认值，
/// 前端主题表里根本没有这个 id。
const FALLBACK_ID: &str = "daylight";

fn resolve(theme_id: &str) -> &'static Caption {
    let by_id = |id: &str| CAPTIONS.iter().find(|entry| entry.id == id);
    by_id(theme_id)
        .or_else(|| by_id(FALLBACK_ID))
        .unwrap_or(&CAPTIONS[0])
}

/// 同一套标题栏色，给 CSS 用的写法。右下角回复弹框（`reply_toast`）拿它当卡片底色 / 文字色，
/// 弹框与标题栏同色，七套主题不用另配一张表。
pub(crate) struct Palette {
    /// `#rrggbb`
    pub bg: String,
    /// `#rrggbb`
    pub fg: String,
    pub dark: bool,
}

pub(crate) fn css_palette(theme_id: &str) -> Palette {
    let caption = resolve(theme_id);
    Palette {
        bg: css_hex(caption.bg),
        fg: css_hex(caption.fg),
        dark: caption.dark,
    }
}

/// `COLORREF` → `#rrggbb`。`rgb()` 是自反的（换两次字节序等于没换），再套一次就回来了。
fn css_hex(colorref: u32) -> String {
    format!("#{:06x}", rgb(colorref))
}

#[cfg(windows)]
mod dwm {
    use std::ffi::c_void;
    use std::sync::Once;

    /// 标题栏按深色画。Win10 1809 起就有。
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    /// 窗口外框颜色。深色标题栏外面套一圈系统浅边会很显眼，所以跟着底色一起设。
    const DWMWA_BORDER_COLOR: u32 = 34;
    /// 标题栏底色。**Win11 22000+ 才有。**
    const DWMWA_CAPTION_COLOR: u32 = 35;
    /// 标题文字色。同样 Win11 22000+。
    const DWMWA_TEXT_COLOR: u32 = 36;
    /// 窗口圆角偏好。Win11 22000+；老系统上被拒，窗口就是直角。
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    /// `DWMWCP_ROUND`：系统标准的 8 px 圆角（随 DPI 缩放）。
    const DWMWCP_ROUND: u32 = 2;

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            attr: u32,
            value: *const c_void,
            value_size: u32,
        ) -> i32;
    }

    /// 老系统上 34/35/36 会被拒（`E_INVALIDARG`）。这时属性 20 仍然生效，标题栏是系统的
    /// 深色而不是主题的精确色——能看，只是不精确。所以这件事报告一次就够，不必每次切主题
    /// 都往日志里塞三行。
    static UNSUPPORTED_REPORTED: Once = Once::new();

    fn set(hwnd: *mut c_void, attr: u32, value: u32) -> i32 {
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attr,
                &value as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
        }
    }

    pub(super) fn paint(hwnd: *mut c_void, bg: u32, fg: u32, dark: bool) {
        set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(dark));
        let precise = [
            set(hwnd, DWMWA_CAPTION_COLOR, bg),
            set(hwnd, DWMWA_TEXT_COLOR, fg),
            set(hwnd, DWMWA_BORDER_COLOR, bg),
        ];
        if precise.iter().any(|hr| *hr != 0) {
            UNSUPPORTED_REPORTED.call_once(|| {
                eprintln!(
                    "[titlebar] 系统不支持精确染色（HRESULT {precise:?}），已回落到深浅两色模式"
                );
            });
        }
    }

    static ROUND_UNSUPPORTED_REPORTED: Once = Once::new();

    /// 无边框弹框窗口的两件事：深浅模式（Win11 的亚克力底色跟它走）+ 系统圆角。
    pub(super) fn style_popup(hwnd: *mut c_void, dark: bool) {
        set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(dark));
        if set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND) != 0 {
            ROUND_UNSUPPORTED_REPORTED.call_once(|| {
                eprintln!("[titlebar] 系统不支持窗口圆角（Win11 之前），弹框按直角显示");
            });
        }
    }
}

/// 把这个窗口的标题栏染成 `theme_id` 对应的颜色。
///
/// 失败只记日志不上抛：染不上顶多是标题栏和界面不同色，不该拦住任何一条调用链。
#[cfg(windows)]
pub fn apply(window: &WebviewWindow, theme_id: &str) {
    let caption = resolve(theme_id);
    match window.hwnd() {
        Ok(handle) => dwm::paint(handle.0, caption.bg, caption.fg, caption.dark),
        Err(e) => eprintln!("[titlebar] 取不到 HWND，跳过染色：{e}"),
    }
}

#[cfg(target_os = "macos")]
pub fn apply(window: &WebviewWindow, theme_id: &str) {
    let theme = if resolve(theme_id).dark {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    };
    if let Err(e) = window.set_theme(Some(theme)) {
        eprintln!("[titlebar] 设置外观失败：{e}");
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn apply(_window: &WebviewWindow, _theme_id: &str) {}

/// 右下角回复弹框（无边框、透明、亚克力）要的两件事：深浅模式跟主题走——Win11 的亚克力底色
/// 按窗口的 `DWMWA_USE_IMMERSIVE_DARK_MODE` 选深浅——外加系统标准圆角。失败只记日志。
#[cfg(windows)]
pub(crate) fn style_popup(window: &WebviewWindow, theme_id: &str) {
    match window.hwnd() {
        Ok(handle) => dwm::style_popup(handle.0, resolve(theme_id).dark),
        Err(e) => eprintln!("[titlebar] 取不到弹框 HWND，跳过圆角与深浅模式：{e}"),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn style_popup(window: &WebviewWindow, theme_id: &str) {
    apply(window, theme_id);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn style_popup(_window: &WebviewWindow, _theme_id: &str) {}

/// 前端预览用。
///
/// 落盘那一次不走这里——`AppShell` 的主题 watchEffect 读的是「预览值 ?? 已保存值」，
/// 预览和保存两种情况都会经过它，一次覆盖。
#[tauri::command]
pub fn linger_apply_titlebar_theme(
    window: WebviewWindow,
    payload: Payload,
) -> Result<Value, String> {
    super::log_call("linger_apply_titlebar_theme", &payload);
    let theme_id = payload
        .as_ref()
        .and_then(|value| value.get("themeId"))
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK_ID);
    apply(&window, theme_id);
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_swaps_to_colorref_byte_order() {
        // #0d1228（aurora 的标题栏色）→ 0x00BBGGRR
        assert_eq!(rgb(0x0d1228), 0x0028120d);
        assert_eq!(rgb(0xffffff), 0x00ffffff);
        assert_eq!(rgb(0x000000), 0x00000000);
    }

    #[test]
    fn fallback_id_is_in_the_table() {
        // 拼错 FALLBACK_ID 的话 resolve 会悄悄退到表里第一个（星海靛青），
        // 表现成「新装用户的标题栏是深色、界面却是浅色」。
        assert!(CAPTIONS.iter().any(|entry| entry.id == FALLBACK_ID));
    }

    #[test]
    fn unknown_ids_land_on_daylight() {
        // "dark" 是 Settings 的默认值，前端表里没有这个 id。
        for id in ["dark", "light", "", "Aurora"] {
            assert_eq!(resolve(id).id, FALLBACK_ID, "id={id}");
        }
        assert_eq!(resolve("aurora").id, "aurora");
    }

    /// 表里存的是 DWM 要的 `0x00BBGGRR`，交给 CSS 前必须换回 `#rrggbb`——
    /// 不换的话 aurora 的深蓝会变成一片红棕。
    #[test]
    fn css_palette_undoes_the_colorref_swap() {
        let aurora = css_palette("aurora");
        assert_eq!(aurora.bg, "#0d1228");
        assert_eq!(aurora.fg, "#eef1ff");
        assert!(aurora.dark);

        let daylight = css_palette("daylight");
        assert_eq!(daylight.bg, "#f6f8fb");
        assert_eq!(daylight.fg, "#142033");
        assert!(!daylight.dark);

        // 认不出的 id 与 resolve 同一归宿。
        let fallback = css_palette("dark");
        assert_eq!(fallback.bg, daylight.bg);
        assert_eq!(fallback.fg, daylight.fg);
        // 高位为 0 时也要补足六位。
        assert_eq!(css_hex(rgb(0x000a0b)), "#000a0b");
    }
}
