//! 「回复到了」的右下角弹框（PC 端）。
//!
//! 与侧栏未读点、提示音同一道闸门：`bridge/mod.rs` 的 `waitRequest` 分支里那个
//! `if !delivered_from_outbox`。手机推送不走这道闸：回复完成就推，只跳过免打扰和系统限制。
//! 它接替的是 2026-08-13 起走的 Windows 系统通知——那条路在本机
//! （`target\release` 直跑、无 AppUserModelID）顶着 PowerShell 的身份发、失败被插件吞掉、
//! 还会被系统「请勿打扰」整个拦下，满足不了「不管在 Linger 还是在别的软件里都要弹」。
//!
//! 弹框是 Linger 自己的一个窗口：置顶、无边框、透明 + 亚克力、系统圆角、不进任务栏、
//! **不抢焦点**（`WS_EX_NOACTIVATE`），贴鼠标所在显示器工作区的右下角——长相照 Windows 11
//! 自己的 toast（Cursor 答完时弹的就是它）。窗口恰好包住卡片栈，没有透明的留白，所以亚克力
//! 就是卡片的底。状态（卡片列表、悬停、倒计时）全在 Rust 这一侧，页面 `frontend/reply-toast.html`
//! 只负责按整份列表重画。方案与取舍见 `docs/plans/2026-09-07-pc-reply-popup-window.md`。

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::window::{Effect, EffectsBuilder};
use tauri::{
    AppHandle, Manager, Monitor, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

/// 弹框窗口标签。
pub const WINDOW_LABEL: &str = "linger-reply-toast";
/// 清扫线程多久看一眼有没有到期的卡。250 ms 的误差人察觉不到。
const HOUSEKEEPING_TICK: Duration = Duration::from_millis(250);
/// 同时最多几张卡。再多就看不过来了，最旧的让位。
pub const MAX_CARDS: usize = 3;
/// 一张卡默认停留多久。系统 toast 约 5 秒，读两行正文再决定点不点，8 秒合适。
pub const CARD_TTL_MS: u64 = 8_000;
/// 鼠标从卡片上移开后至少再留这么久，免得刚移开就消失。
pub const UNHOVER_GRACE_MS: u64 = 1_500;

/// 卡片几何（逻辑像素）。与 `frontend/reply-toast.html` 的 CSS 逐字对应，两边要一起改。
/// 窗口 = 卡片栈本身（宽 `CARD_WIDTH`，高 `n × CARD_HEIGHT`），多张卡之间是分隔线而不是空隙——
/// 亚克力铺满整个窗口，留空隙就会露出一条毛玻璃的缝。
pub const CARD_WIDTH: f64 = 400.0;
pub const CARD_HEIGHT: f64 = 140.0;
/// 窗口边到工作区边的距离，与 Windows 11 toast 贴屏角的留白同量级。
pub const SCREEN_MARGIN: f64 = 16.0;

/// 一张卡。序列化给页面时不带 `expires_at`——倒计时是 Rust 的事。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: u64,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub title: String,
    /// 项目目录的最后一段（`C:/lcc/workspace/empty/linger` → `linger`），没归类就没有。
    #[serde(rename = "workspaceTail")]
    pub workspace_tail: Option<String>,
    pub body: String,
    /// 毫秒时间戳，页面据此显示 `HH:MM`。
    pub ts: u64,
    #[serde(skip)]
    pub expires_at: u64,
}

/// 弹不弹（纯函数，单测在下面）。
///
/// 只有一种「人正对着它」的情形不弹：这条会话就是屏幕上显示的活动会话，**且** Linger 主窗口
/// 有键盘焦点。两条缺一条都弹——Linger 在后台时活动会话答完，正是最需要叫人的时候。
/// 托管中的会话无论如何不弹，与提示音、未读点同一条规则。
pub fn should_popup(
    session_id: &str,
    active: Option<&str>,
    main_focused: bool,
    managed: bool,
) -> bool {
    if managed {
        return false;
    }
    !(main_focused && active == Some(session_id))
}

/// 新卡进栈：同一会话只留最新的一张（换掉旧的、挪到最上、倒计时重头算），超过上限丢最旧的。
pub fn push_card(cards: &mut Vec<Card>, card: Card) {
    cards.retain(|existing| existing.session_id != card.session_id);
    cards.insert(0, card);
    cards.truncate(MAX_CARDS);
}

/// 清掉到期的卡。鼠标停在栈上时一张都不动。返回 true = 真掉了卡，调用方据此决定要不要重画。
pub fn expire(cards: &mut Vec<Card>, now: u64, hovered: bool) -> bool {
    if hovered {
        return false;
    }
    let before = cards.len();
    cards.retain(|card| card.expires_at > now);
    cards.len() != before
}

/// 鼠标离开后给每张卡至少 [`UNHOVER_GRACE_MS`] 的余量。悬停期间到期的卡不该在移开那一瞬消失。
pub fn extend_after_hover(cards: &mut [Card], now: u64) {
    for card in cards {
        card.expires_at = card.expires_at.max(now + UNHOVER_GRACE_MS);
    }
}

/// 从 `reply_notice` 的载荷（`{ sessionId, title, workspace, body, ts }`）造一张卡。
/// 缺 `sessionId` 就造不出来——没有会话可跳，卡片就没有意义。
pub fn card_from_notice(notice: &Value, id: u64, now: u64) -> Option<Card> {
    let session_id = notice.get("sessionId")?.as_str()?.trim();
    if session_id.is_empty() {
        return None;
    }
    let title = notice
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(session_id)
        .to_string();
    let body = notice
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let ts = notice.get("ts").and_then(Value::as_u64).unwrap_or(now);
    Some(Card {
        id,
        session_id: session_id.to_string(),
        title,
        workspace_tail: workspace_tail(notice.get("workspace").and_then(Value::as_str)),
        body,
        ts,
        expires_at: now + CARD_TTL_MS,
    })
}

/// 项目路径的最后一段。两种斜杠都认，末尾的斜杠不算。
pub fn workspace_tail(workspace: Option<&str>) -> Option<String> {
    let trimmed = workspace?.trim().trim_end_matches(['/', '\\']);
    let tail = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    (!tail.is_empty()).then(|| tail.to_string())
}

/// 窗口的物理像素矩形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 按卡片数算窗口该多大、贴在工作区（已扣掉任务栏）右下角的哪里。
///
/// `work_area` 是 `(x, y, width, height)`，物理像素；`scale` 是那块显示器的缩放。
/// 左上角不越过工作区左上角：副屏坐标可以是负数，所以下限是工作区原点而不是 0。
pub fn layout(work_area: (i32, i32, u32, u32), scale: f64, count: usize) -> Rect {
    let n = count.clamp(1, MAX_CARDS) as f64;
    let width = (CARD_WIDTH * scale).round() as u32;
    let height = (n * CARD_HEIGHT * scale).round() as u32;
    let margin = (SCREEN_MARGIN * scale).round() as i32;
    let (area_x, area_y, area_width, area_height) = work_area;
    let x = area_x + area_width as i32 - width as i32 - margin;
    let y = area_y + area_height as i32 - height as i32 - margin;
    Rect {
        x: x.max(area_x),
        y: y.max(area_y),
        width,
        height,
    }
}

/// 交给页面 `render` 的整份载荷：主题色 + 全部卡片（新的在前）。
pub fn render_payload(cards: &[Card], theme_id: &str) -> Value {
    let palette = crate::commands::titlebar::css_palette(theme_id);
    json!({
        "theme": { "bg": palette.bg, "fg": palette.fg, "dark": palette.dark },
        "cards": cards,
    })
}

/// `eval` 进页面的那一句。页面还没把 `__lingerToast` 挂上时静默跳过，不抛错。
pub fn render_script(payload: &Value) -> String {
    format!("window.__lingerToast&&window.__lingerToast.render({payload})")
}

/// 点卡片后告诉主窗口切到哪条会话，并带上最后一条回复。
///
/// 主窗口这时往往已经有这条会话的旧消息。带上最后一条，聊天不用等下一帧整库
/// `linger:state` 解析完才把刚写完的回复画出来。
pub fn open_session_event(session_id: &str, last_message: Option<Value>) -> Value {
    json!({
        "sessionId": session_id,
        "lastMessage": last_message.unwrap_or(Value::Null),
    })
}

// ---------------------------------------------------------------------------
// 以下是有状态的部分：卡片栈、窗口、清扫线程。全部窗口操作都在主线程上串行执行。
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Inner {
    /// 新的在前。
    cards: Vec<Card>,
    /// 鼠标停在栈上。期间不清卡。
    hovered: bool,
    /// 页面已经把 `__lingerToast` 挂上了（`reply_toast_ready`）。没就绪之前不 `eval`、也不 show。
    ready: bool,
    next_id: u64,
    /// 清扫线程在跑。栈空了它自己退出并清掉这个标记。
    housekeeping: bool,
}

/// 弹框状态，`app.manage` 一份。必须排在 `bridge::start` 之前 manage：桥接线程一起来就会来取。
#[derive(Default)]
pub struct ToastState {
    inner: Mutex<Inner>,
}

impl ToastState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 锁里只有几个字段的赋值，毒了也没有半成品可言，接着用。
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn now_ms() -> u64 {
    u64::try_from(crate::store::now_ms()).unwrap_or(0)
}

/// 主窗口此刻有没有键盘焦点。tao 按 `WM_ACTIVATE` / `WM_SETFOCUS` 维护，任意线程可读。
/// 取不到窗口（还没建、已关）按「没焦点」算：宁可多弹一次。
fn main_window_focused(app: &AppHandle) -> bool {
    app.get_webview_window(crate::MAIN_WINDOW_LABEL)
        .and_then(|window| window.is_focused().ok())
        .unwrap_or(false)
}

/// 「回复到了」的入口，`bridge/mod.rs` 的 `waitRequest` 分支调它。
///
/// 闸门用的活动会话是 `persist_wait_request` **之后**的值——那才是用户屏幕上此刻显示的会话
/// （只有无活动会话 / 活动会话已被删时才会切，见 `should_focus_wait_session`）。不弹时只记一行日志。
pub fn notify(app: Option<&AppHandle>, notice: Option<&Value>) {
    let (Some(app), Some(notice)) = (app, notice) else {
        return;
    };
    let Some(state) = app.try_state::<ToastState>() else {
        eprintln!("[reply-toast] ToastState 未 manage，跳过");
        return;
    };
    let session_id = notice
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (active, managed) = app.state::<crate::store::Store>().read(|d| {
        (
            d.sessions.active_session_id.clone(),
            crate::reply_sound::is_auto_managed(&d.settings, session_id),
        )
    });
    let focused = main_window_focused(app);
    if !should_popup(session_id, active.as_deref(), focused, managed) {
        eprintln!(
            "[reply-toast] skip session={session_id} active={active:?} focused={focused} managed={managed}"
        );
        return;
    }
    let now = now_ms();
    let start_housekeeping = {
        let mut inner = state.lock();
        inner.next_id += 1;
        let Some(card) = card_from_notice(notice, inner.next_id, now) else {
            return;
        };
        push_card(&mut inner.cards, card);
        let start = !inner.housekeeping;
        inner.housekeeping = true;
        start
    };
    if start_housekeeping {
        spawn_housekeeping(app.clone());
    }
    schedule_sync(app);
}

/// 页面加载完、把 `__lingerToast` 挂上了。此前到达的卡片这一刻补画出来。
pub fn mark_ready(app: &AppHandle) {
    let Some(state) = app.try_state::<ToastState>() else {
        return;
    };
    state.lock().ready = true;
    schedule_sync(app);
}

/// 鼠标进出卡片栈。离开时给每张卡补足余量，免得刚移开就消失。
pub fn set_hovered(app: &AppHandle, hovered: bool) {
    let Some(state) = app.try_state::<ToastState>() else {
        return;
    };
    let mut inner = state.lock();
    inner.hovered = hovered;
    if !hovered {
        let now = now_ms();
        extend_after_hover(&mut inner.cards, now);
    }
}

/// 用户点了某张卡：撤掉这条会话的全部卡片，把会话号交回给调用方去切换、叫窗口。
pub fn open(app: &AppHandle, id: u64) -> Option<String> {
    let state = app.try_state::<ToastState>()?;
    let session_id = {
        let mut inner = state.lock();
        let session_id = inner
            .cards
            .iter()
            .find(|card| card.id == id)?
            .session_id
            .clone();
        inner.cards.retain(|card| card.session_id != session_id);
        session_id
    };
    schedule_sync(app);
    Some(session_id)
}

/// 用户点了某张卡的 ×。
pub fn close(app: &AppHandle, id: u64) {
    let Some(state) = app.try_state::<ToastState>() else {
        return;
    };
    let changed = {
        let mut inner = state.lock();
        let before = inner.cards.len();
        inner.cards.retain(|card| card.id != id);
        inner.cards.len() != before
    };
    if changed {
        schedule_sync(app);
    }
}

/// 用户在主窗口里自己点开了这条会话：它的卡片同步撤掉——卡片就是「未读」，读了就清。
pub fn dismiss_session(app: &AppHandle, session_id: &str) {
    let Some(state) = app.try_state::<ToastState>() else {
        return;
    };
    let changed = {
        let mut inner = state.lock();
        let before = inner.cards.len();
        inner.cards.retain(|card| card.session_id != session_id);
        inner.cards.len() != before
    };
    if changed {
        schedule_sync(app);
    }
}

/// 把一次 `sync` 投递到主线程。窗口的建 / 摆 / 显隐 / eval 都得在那儿做，也顺带全串行了。
fn schedule_sync(app: &AppHandle) {
    let handle = app.clone();
    if let Err(e) = app.run_on_main_thread(move || sync(&handle)) {
        eprintln!("[reply-toast] 投递到主线程失败：{e}");
    }
}

/// 让窗口与卡片栈一致（主线程）。
///
/// 空栈 → 藏窗口。非空 → 确保窗口存在；页面还没就绪就先不露面（`mark_ready` 会再来一次），
/// 就绪了就按卡片数摆好尺寸位置 → 先画 → 再 show，第一帧就是有内容的。
fn sync(app: &AppHandle) {
    let Some(state) = app.try_state::<ToastState>() else {
        return;
    };
    let (cards, ready) = {
        let inner = state.lock();
        (inner.cards.clone(), inner.ready)
    };
    let existing = app.get_webview_window(WINDOW_LABEL);
    if cards.is_empty() {
        if let Some(window) = existing {
            if let Err(e) = window.hide() {
                eprintln!("[reply-toast] hide 失败：{e}");
            }
        }
        return;
    }
    let window = match existing {
        Some(window) => window,
        None => match build_window(app) {
            Ok(window) => window,
            Err(e) => {
                // 弹框窗口建不出来（WebView2 出问题之类）：退回系统通知，别让回复静默溜走。
                eprintln!("[reply-toast] 建窗失败，回落系统通知：{e}");
                for card in &cards {
                    crate::bridge::notify_system(app, &card.title, &card.body);
                }
                state.lock().cards.clear();
                return;
            }
        },
    };
    if !ready {
        return;
    }
    if let Some(monitor) = pick_monitor(app, &window) {
        let area = monitor.work_area();
        let rect = layout(
            (
                area.position.x,
                area.position.y,
                area.size.width,
                area.size.height,
            ),
            monitor.scale_factor(),
            cards.len(),
        );
        place(&window, rect);
        // 跨到另一块缩放不同的显示器时，Windows 会按新 DPI 重算一次尺寸把我们的覆盖掉；
        // 摆完量一下，不对就再摆一次（同 DPI 下第一次就准，不会走到这里）。
        if window
            .outer_size()
            .map(|size| size.width != rect.width || size.height != rect.height)
            .unwrap_or(false)
        {
            place(&window, rect);
        }
    }
    let theme = app
        .state::<crate::store::Store>()
        .read(|d| d.settings.color_theme.clone());
    // 亚克力底色的深浅跟主题走；主题可能刚被改过，每次都重设一遍，反正只是两个 DWM 属性。
    crate::commands::titlebar::style_popup(&window, &theme);
    if let Err(e) = window.eval(render_script(&render_payload(&cards, &theme))) {
        eprintln!("[reply-toast] eval 失败：{e}");
    }
    if let Err(e) = window.show() {
        eprintln!("[reply-toast] show 失败：{e}");
    }
}

/// 建弹框窗口（藏着建）。页面加载完会调 `reply_toast_ready`，那时才露面。
///
/// `focusable(false)` 是这个窗口的命：它变成 `WS_EX_NOACTIVATE`，弹出来不抢当前应用的键盘焦点，
/// 点它也不激活它。`transparent(true)` + 亚克力：页面里半透明的卡片底下透出毛玻璃，就是 Win11
/// toast 的那层质感；不支持亚克力的系统上退化成一张微透的卡，照样能读。
/// `shadow(false)`：tao 给无边框窗加影子的办法是在客户区外包一圈看不见的框，窗口尺寸就不再等于
/// 卡片尺寸，摆放全乱；圆角与深浅模式由 `titlebar::style_popup` 用 DWM 属性单独设。
fn build_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let window = WebviewWindowBuilder::new(
        app,
        WINDOW_LABEL,
        WebviewUrl::App("reply-toast.html".into()),
    )
    .title("Linger 提醒")
    .inner_size(CARD_WIDTH, CARD_HEIGHT)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .effects(EffectsBuilder::new().effect(Effect::Acrylic).build())
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .minimizable(false)
    .maximizable(false)
    .focusable(false)
    .focused(false)
    .visible(false)
    .build()?;
    // 窗口没了（webview 崩掉之类）就把就绪标记收回，下一张卡重新建、重新握手。
    let handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            if let Some(state) = handle.try_state::<ToastState>() {
                state.lock().ready = false;
            }
        }
    });
    eprintln!("[reply-toast] window built");
    Ok(window)
}

/// 卡片该出在哪块显示器：鼠标所在的 → 主窗口所在的 → 主显示器 → 弹框自己所在的。
/// 鼠标在哪，人的注意力就在哪。
fn pick_monitor(app: &AppHandle, toast: &WebviewWindow) -> Option<Monitor> {
    if let Ok(cursor) = app.cursor_position() {
        if let Ok(Some(monitor)) = app.monitor_from_point(cursor.x, cursor.y) {
            return Some(monitor);
        }
    }
    if let Some(main) = app.get_webview_window(crate::MAIN_WINDOW_LABEL) {
        if let Ok(Some(monitor)) = main.current_monitor() {
            return Some(monitor);
        }
    }
    if let Ok(Some(monitor)) = app.primary_monitor() {
        return Some(monitor);
    }
    toast.current_monitor().ok().flatten()
}

#[cfg(windows)]
mod user32 {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        pub fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    /// 不改 Z 序（置顶由 tao 的 `always_on_top` 管着）。
    pub const SWP_NOZORDER: u32 = 0x0004;
    /// 不激活。这个窗口本来就是 `WS_EX_NOACTIVATE`，这里再钉一遍。
    pub const SWP_NOACTIVATE: u32 = 0x0010;
    pub const SWP_NOOWNERZORDER: u32 = 0x0200;
}

/// 位置与尺寸一步到位。
///
/// Windows 上直接 `SetWindowPos`：位置、尺寸一次改完，已可见时再进一张卡不会先跳一下再长高。
/// 拿不到 HWND 就退回 Tauri 的两步写法。
#[cfg(windows)]
fn place(window: &WebviewWindow, rect: Rect) {
    match window.hwnd() {
        Ok(hwnd) => {
            let ok = unsafe {
                user32::SetWindowPos(
                    hwnd.0,
                    std::ptr::null_mut(),
                    rect.x,
                    rect.y,
                    rect.width as i32,
                    rect.height as i32,
                    user32::SWP_NOZORDER | user32::SWP_NOACTIVATE | user32::SWP_NOOWNERZORDER,
                )
            };
            if ok == 0 {
                eprintln!("[reply-toast] SetWindowPos 失败，改走 Tauri 两步摆放");
                place_two_step(window, rect);
            }
        }
        Err(e) => {
            eprintln!("[reply-toast] 取不到 HWND（{e}），改走 Tauri 两步摆放");
            place_two_step(window, rect);
        }
    }
}

#[cfg(not(windows))]
fn place(window: &WebviewWindow, rect: Rect) {
    place_two_step(window, rect);
}

fn place_two_step(window: &WebviewWindow, rect: Rect) {
    if let Err(e) = window.set_size(tauri::PhysicalSize::new(rect.width, rect.height)) {
        eprintln!("[reply-toast] set_size 失败：{e}");
    }
    if let Err(e) = window.set_position(tauri::PhysicalPosition::new(rect.x, rect.y)) {
        eprintln!("[reply-toast] set_position 失败：{e}");
    }
}

/// 清扫线程：每 [`HOUSEKEEPING_TICK`] 清一次到期的卡，掉了卡就重画；栈空了就退出。
fn spawn_housekeeping(app: AppHandle) {
    let worker = app.clone();
    let spawned = std::thread::Builder::new()
        .name("linger-reply-toast".into())
        .spawn(move || loop {
            let app = &worker;
            std::thread::sleep(HOUSEKEEPING_TICK);
            let Some(state) = app.try_state::<ToastState>() else {
                return;
            };
            let (changed, empty) = {
                let mut inner = state.lock();
                let hovered = inner.hovered;
                let changed = expire(&mut inner.cards, now_ms(), hovered);
                let empty = inner.cards.is_empty();
                if empty {
                    // 与 `notify` 里「没人在跑就起一个」的判断在同一把锁下，不会漏起也不会双起。
                    inner.housekeeping = false;
                }
                (changed, empty)
            };
            if changed {
                schedule_sync(app);
            }
            if empty {
                return;
            }
        });
    if let Err(e) = spawned {
        eprintln!("[reply-toast] 起清扫线程失败：{e}");
        if let Some(state) = app.try_state::<ToastState>() {
            state.lock().housekeeping = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: u64, session: &str, expires_at: u64) -> Card {
        Card {
            id,
            session_id: session.into(),
            title: format!("会话 {session}"),
            workspace_tail: Some("linger".into()),
            body: "正文".into(),
            ts: 1_757_000_000_000,
            expires_at,
        }
    }

    #[test]
    fn should_popup_only_skips_the_session_the_user_is_looking_at() {
        // 正看着它：不弹。
        assert!(!should_popup("s1", Some("s1"), true, false));
        // 是活动会话但 Linger 在后台：人不在电脑前，最该弹。
        assert!(should_popup("s1", Some("s1"), false, false));
        // 看着别的会话：弹（Linger 在前台也弹）。
        assert!(should_popup("s2", Some("s1"), true, false));
        assert!(should_popup("s2", Some("s1"), false, false));
        // 还没有活动会话：弹。
        assert!(should_popup("s1", None, true, false));
        // 托管的会话：无论哪种都不弹。
        assert!(!should_popup("s2", Some("s1"), false, true));
        assert!(!should_popup("s1", None, false, true));
    }

    #[test]
    fn push_card_replaces_the_same_session_and_keeps_the_newest_three() {
        let mut cards = Vec::new();
        push_card(&mut cards, card(1, "a", 10));
        push_card(&mut cards, card(2, "b", 20));
        // 同一会话再来一条：换掉旧的、挪到最上，栈里仍只有两张。
        push_card(&mut cards, card(3, "a", 30));
        assert_eq!(
            cards.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![3, 2],
            "a 的旧卡该被换掉且新卡在最上"
        );
        assert_eq!(cards[0].expires_at, 30, "倒计时重头算");

        push_card(&mut cards, card(4, "c", 40));
        push_card(&mut cards, card(5, "d", 50));
        assert_eq!(cards.len(), MAX_CARDS);
        assert_eq!(
            cards.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![5, 4, 3],
            "第四张进来，最旧的 b 出去；顺序新→旧"
        );
    }

    #[test]
    fn expire_waits_while_hovered_and_grants_grace_after_unhover() {
        let mut cards = vec![card(1, "a", 1_000), card(2, "b", 5_000)];
        // 悬停期间到期也不掉。
        assert!(!expire(&mut cards, 2_000, true));
        assert_eq!(cards.len(), 2);
        // 移开后至少再留 1.5 s：到期的 a 被延到 now + grace，没到期的 b 不动。
        extend_after_hover(&mut cards, 2_000);
        assert_eq!(cards[0].expires_at, 2_000 + UNHOVER_GRACE_MS);
        assert_eq!(cards[1].expires_at, 5_000);
        // 余量之内不掉，之后掉；返回值只在真掉了卡时为 true。
        assert!(!expire(&mut cards, 3_000, false));
        assert!(expire(&mut cards, 3_500, false));
        assert_eq!(cards.iter().map(|c| c.id).collect::<Vec<_>>(), vec![2]);
        assert!(!expire(&mut cards, 3_600, false), "没掉卡就不该要求重画");
    }

    #[test]
    fn layout_anchors_the_stack_to_the_bottom_right_of_the_work_area() {
        // 主屏 1920×1040（任务栏 40 px 扣掉了），100% 缩放。窗口就是卡片本身，没有留白。
        let one = layout((0, 0, 1920, 1040), 1.0, 1);
        assert_eq!(one.width, CARD_WIDTH as u32);
        assert_eq!(one.height, CARD_HEIGHT as u32);
        assert_eq!(
            one.x + one.width as i32,
            1920 - SCREEN_MARGIN as i32,
            "右边贴边距"
        );
        assert_eq!(
            one.y + one.height as i32,
            1040 - SCREEN_MARGIN as i32,
            "下边贴边距"
        );

        // 三张：只长高、只往上长，右下角不动。
        let three = layout((0, 0, 1920, 1040), 1.0, 3);
        assert_eq!(three.width, one.width);
        assert_eq!(three.x, one.x);
        assert_eq!(three.y + three.height as i32, one.y + one.height as i32);
        assert_eq!(
            three.height - one.height,
            (2.0 * CARD_HEIGHT) as u32,
            "每多一张长一个 CARD_HEIGHT（卡之间是分隔线，不留空隙）"
        );

        // 150% 缩放：全部按物理像素放大。
        let scaled = layout((0, 0, 2880, 1560), 1.5, 1);
        assert_eq!(scaled.width, (CARD_WIDTH * 1.5).round() as u32);
        assert_eq!(scaled.height, (CARD_HEIGHT * 1.5).round() as u32);
        assert_eq!(
            scaled.x + scaled.width as i32,
            2880 - (SCREEN_MARGIN * 1.5).round() as i32
        );

        // Retina 2x：工作区已经是物理像素，逻辑卡片只乘一次 scale。
        let retina = layout((0, 0, 2880, 1800), 2.0, 1);
        assert_eq!(retina.width, (CARD_WIDTH * 2.0).round() as u32);
        assert_eq!(retina.height, (CARD_HEIGHT * 2.0).round() as u32);
        assert_ne!(retina.width, (CARD_WIDTH * 4.0).round() as u32);

        // 副屏在主屏右侧（x 偏移 2560）：偏移原样带出。
        let right = layout((2560, 0, 1920, 1040), 1.0, 1);
        assert_eq!(right.x, one.x + 2560);
        assert_eq!(right.y, one.y);
        // 副屏在主屏左侧（负坐标）：合法，不能被夹成 0。
        let left = layout((-1920, 0, 1920, 1040), 1.0, 1);
        assert_eq!(left.x, one.x - 1920);
        assert!(left.x < 0);

        // 工作区小到装不下：不越过工作区左上角。
        let tiny = layout((100, 50, 300, 200), 1.0, 3);
        assert_eq!((tiny.x, tiny.y), (100, 50));

        // 0 张按 1 张算（调用方不会传 0，但别让它算出负高）；超过上限按上限算。
        assert_eq!(layout((0, 0, 1920, 1040), 1.0, 0), one);
        assert_eq!(layout((0, 0, 1920, 1040), 1.0, 9), three);
    }

    #[test]
    fn card_from_notice_takes_the_notice_fields_and_the_workspace_tail() {
        let notice = json!({
            "sessionId": "mcp-1-1",
            "title": "改一下登录页",
            "workspace": "C:/lcc/workspace/empty/linger",
            "body": "已经改好了，请看。",
            "ts": 1_757_000_000_123u64,
        });
        let card = card_from_notice(&notice, 7, 1_000).expect("载荷齐全就该造得出");
        assert_eq!(card.id, 7);
        assert_eq!(card.session_id, "mcp-1-1");
        assert_eq!(card.title, "改一下登录页");
        assert_eq!(card.workspace_tail.as_deref(), Some("linger"));
        assert_eq!(card.body, "已经改好了，请看。");
        assert_eq!(card.ts, 1_757_000_000_123);
        assert_eq!(card.expires_at, 1_000 + CARD_TTL_MS);

        // 标题空着就退回会话号；ts 缺就用现在；workspace 为 null 就没有尾段。
        let bare = card_from_notice(
            &json!({ "sessionId": "s9", "title": "  ", "workspace": null }),
            1,
            5_000,
        )
        .unwrap();
        assert_eq!(bare.title, "s9");
        assert_eq!(bare.ts, 5_000);
        assert_eq!(bare.workspace_tail, None);
        assert_eq!(bare.body, "");

        // 没有会话号就没有卡。
        assert!(card_from_notice(&json!({ "title": "x" }), 1, 0).is_none());
        assert!(card_from_notice(&json!({ "sessionId": "   " }), 1, 0).is_none());

        let event = open_session_event(
            "mcp-1-1",
            Some(json!({
                "id": "m9",
                "role": "assistant",
                "ts": 9,
                "body": "最新回复",
            })),
        );
        assert_eq!(event["sessionId"], "mcp-1-1");
        assert_eq!(event["lastMessage"]["body"], "最新回复");
        assert!(open_session_event("s", None)["lastMessage"].is_null());

        // 两种斜杠、末尾斜杠。
        assert_eq!(
            workspace_tail(Some(r"C:\lcc\workspace\empty\linger\")).as_deref(),
            Some("linger")
        );
        assert_eq!(
            workspace_tail(Some("/home/u/proj/")).as_deref(),
            Some("proj")
        );
        assert_eq!(workspace_tail(Some("   ")), None);
        assert_eq!(workspace_tail(None), None);
    }

    #[test]
    fn render_script_is_one_call_with_json_that_parses_back() {
        let cards = vec![card(1, "a", 0), card(2, "b", 0)];
        let payload = render_payload(&cards, "aurora");
        let script = render_script(&payload);
        let prefix = "window.__lingerToast&&window.__lingerToast.render(";
        assert!(script.starts_with(prefix), "{script}");
        assert!(script.ends_with(')'), "{script}");
        let inner = &script[prefix.len()..script.len() - 1];
        let parsed: Value = serde_json::from_str(inner).expect("中间那段必须是合法 JSON");
        assert_eq!(parsed, payload);
        assert_eq!(parsed["theme"]["bg"], "#0d1228");
        assert_eq!(parsed["theme"]["dark"], true);
        assert_eq!(parsed["cards"].as_array().map(Vec::len), Some(2));
        assert_eq!(parsed["cards"][0]["sessionId"], "a");
        assert_eq!(parsed["cards"][0]["workspaceTail"], "linger");
        assert!(
            parsed["cards"][0].get("expires_at").is_none()
                && parsed["cards"][0].get("expiresAt").is_none(),
            "倒计时不该漏给页面"
        );
    }
}
