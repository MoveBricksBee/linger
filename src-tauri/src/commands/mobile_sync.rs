//! 手机同步的命令面。逻辑都在 `crate::mobile`，这里只做取数——
//! 设置抽屉「手机同步」块靠它显示运行状态；「打开配对页」由 [`mobile_sync_open_pair`]
//! 在 Linger 自己的窗口里开，不经系统浏览器。

use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};

use crate::mobile::{self, MobileState};
use crate::store::Store;

/// 配对窗口的 label。只此一个：再点「打开配对页」复用并刷新，不开第二个。
const PAIR_WINDOW_LABEL: &str = "linger-mobile-pair";

/// 返回形状（SettingsModal 消费）：
/// - `enabled` / `portSetting`：settings.json 里的期望值；
/// - `running` / `boundPort`：服务实际状态（端口改了没重启时两者会不一致）；
/// - `pairUrl`：桌面自己打开配对页用（loopback + token），没跑起来就是 null；
/// - `appUrl`：手机局域网直连地址（扫码内容），拿不到局域网 IP 时为 null；
/// - `relay`：中继出站状态——`configured`（地址与账号会话齐且开关开）/ `online`（最近一次 pull 成功）/
///   `lastError`（离线原因；被另一台电脑顶掉时是「这个账号已在另一台电脑登录」）/
///   `remoteUrl`（中继根地址，手机用同一邮箱登录，地址里没有桌面 token）。
#[tauri::command(async)]
pub fn mobile_sync_status(
    store: State<Store>,
    mobile: State<MobileState>,
) -> Result<Value, String> {
    let (enabled, port_setting) =
        store.read(|d| (d.settings.mobile_sync_enabled, d.settings.mobile_sync_port));
    let running = mobile.enabled() && mobile.port().is_some();
    let relay = mobile.relay_snapshot();
    Ok(json!({
        "enabled": enabled,
        "portSetting": port_setting,
        "running": running,
        "e2eeRequired": store.read(|d|d.settings.mobile_e2ee_required),
        "boundPort": mobile.port(),
        "clientCount": mobile.client_count(),
        "pairUrl": mobile::pair_url(&mobile),
        "appUrl": mobile::app_url(&mobile),
        "relay": {
            "configured": relay.configured,
            "url": relay.url,
            "online": relay.online,
            "lastError": relay.last_error,
            "remoteUrl": mobile::remote_app_url(&mobile),
        },
    }))
}

#[tauri::command]
pub fn mobile_sync_security(app:AppHandle,required:bool)->Result<Value,String>{
    let store=app.state::<Store>();
    let mut settings=store.read(|d|d.settings.clone());settings.mobile_e2ee_required=required;
    store.op_update_settings(settings)?;
    crate::quick_commands::pause_account(&app);
    mobile::apply_from_settings(&app);
    crate::quick_commands::on_account_changed(&app);
    Ok(json!({"ok":true,"required":required}))
}

/// 在 Linger 自己的窗口里打开配对页。
///
/// 之前走系统浏览器：默认浏览器若是常驻的 Chrome，新标签开在背后的窗口里、不抢前台，
/// 用户看到的就是「点了没反应」。自己开窗口就没有这个问题，也不把带 token 的地址交给
/// 浏览器历史。窗口已在 → 导航到最新地址（token 重置后能看到新码）并置前。
#[tauri::command]
pub async fn mobile_sync_open_pair(
    app: AppHandle,
    mobile: State<'_, MobileState>,
) -> Result<Value, String> {
    let url = mobile::pair_url(&mobile)
        .ok_or_else(|| "手机同步还没在运行：先打开开关并点「保存」".to_string())?;
    let target: tauri::Url = url.parse().map_err(|e| format!("pair url {url}: {e}"))?;

    if let Some(existing) = app.get_webview_window(PAIR_WINDOW_LABEL) {
        existing
            .navigate(target)
            .map_err(|e| format!("refresh pair window: {e}"))?;
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return Ok(json!({ "opened": true, "existed": true }));
    }

    // 与 `open_authorized_main_window` 同一套顺序：先藏着建 → 染标题栏 → 再露面，
    // 深色主题下才不会先白闪一条标题栏。
    let window = WebviewWindowBuilder::new(&app, PAIR_WINDOW_LABEL, WebviewUrl::External(target))
        .title("Linger · 手机配对")
        .inner_size(560.0, 820.0)
        .min_inner_size(420.0, 600.0)
        .center()
        .visible(false)
        .build()
        .map_err(|e| format!("build pair window: {e}"))?;
    let theme = app
        .state::<Store>()
        .read(|data| data.settings.color_theme.clone());
    super::titlebar::apply(&window, &theme);
    let _ = window.show();
    let _ = window.set_focus();
    Ok(json!({ "opened": true, "existed": false }))
}
