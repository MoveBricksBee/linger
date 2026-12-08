//! Main-window chrome shared by startup, activation recovery and native checks.
use tauri::{Manager, Runtime, WebviewWindowBuilder};

pub(crate) fn configure<R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'_, R, M>,
) -> WebviewWindowBuilder<'_, R, M> {
    #[cfg(windows)]
    let builder = builder
        .decorations(false)
        .shadow(true)
        .initialization_script(
            r#"document.addEventListener('DOMContentLoaded', () => {
                document.documentElement.dataset.lingerTitlebar = 'windows';
            }, { once: true });"#,
        );
    // AppKit continues to own the traffic lights and resizing on Mac.
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 18.0))
        .initialization_script(
            r#"document.addEventListener('DOMContentLoaded', () => {
                document.documentElement.dataset.lingerTitlebar = 'macos';
            }, { once: true });"#,
        );
    builder
}
