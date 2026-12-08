//! Linger 桌面端的 KeyForge 客户端。
//!
//! 发码、作废、设备绑定和验签都在 KeyForge。这里只兑换 `POST /api/v1/activate`、
//! 按间隔心跳，并把结果填进访问门已经在读的字段。产品 id 固定为 `linger`，
//! 别的产品的激活码会被拒绝。

mod client;
mod codec;
mod device;
mod gate;
mod policy;
mod store;
mod verify;

pub use gate::{AccessBlock, LicenseGate};

pub const ACCESS_CHANGED: &str = "linger:activation-access";

pub fn guard_desktop(
    handler: impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static {
    use std::sync::Arc;
    use tauri::Manager;

    move |invoke| {
        if !available_while_locked(invoke.message.command()) {
            let webview = invoke.message.webview();
            if let Some(blocked) = webview.try_state::<Arc<LicenseGate>>()
                .and_then(|gate| gate.access_block())
            {
                invoke.resolver.reject(blocked.message());
                return true;
            }
        }
        handler(invoke)
    }
}

fn available_while_locked(command: &str) -> bool {
    matches!(
        command,
        "get_activation_status"
            | "retry_activation_policy"
            | "get_access_identity_preview"
            | "get_launch_color_theme"
            | "activation_redeem_invite_code"
            | "recover_activation"
            | "open_authorized_main_window"
            | "revoke_local_activation_and_show_access"
            | "linger_get_platform"
            | "linger_apply_titlebar_theme"
            | "linger_focus_main_window"
            | "linger_force_exit"
            | "get_close_eligibility"
            | "reply_toast_ready"
            | "reply_toast_close"
            | "reply_toast_hover"
            | "reply_toast_open"
            | "reply_delivery_status"
            | "stop_session"
            | "stop_sessions"
    )
}

pub const PRODUCT_ID: &str = "linger";
pub const LICENSE_BASE: &str = match option_env!("LINGER_MANAGED_LICENSE_BASE") {
    Some(origin) => origin,
    None => "https://license.example.invalid",
};

pub fn invite_code_from(payload: &Option<serde_json::Value>) -> String {
    payload
        .as_ref()
        .and_then(|value| {
            value
                .get("inviteCode")
                .or_else(|| value.get("code"))
                .and_then(|item| item.as_str())
        })
        .unwrap_or("")
        .trim()
        .to_string()
}

fn random_bytes(buf: &mut [u8]) {
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            fn SystemFunction036(buffer: *mut u8, length: u32) -> u8;
        }
        let ok = unsafe { SystemFunction036(buf.as_mut_ptr(), buf.len() as u32) };
        if ok != 0 {
            return;
        }
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
            if file.read_exact(buf).is_ok() {
                return;
            }
        }
    }
    let ticks = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    for (index, byte) in buf.iter_mut().enumerate() {
        *byte = ((ticks >> ((index % 8) * 8)) as u8).wrapping_add(index as u8);
    }
}
