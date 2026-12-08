//! Recover the main WebView from device emulation accidentally left by a debugger.
//! CSS cannot resize a WebView's backing surface or clear CDP device overrides.

#[cfg(windows)]
pub const INIT_SCRIPT: &str = include_str!("../../frontend/assets/linger-viewport.js");
#[cfg(not(windows))]
pub const INIT_SCRIPT: &str = "";

#[tauri::command]
pub fn repair_main_viewport(
    window: tauri::WebviewWindow,
    width: f64,
    height: f64,
    dpr: f64,
) -> Result<bool, String> {
    if window.label() != crate::MAIN_WINDOW_LABEL {
        return Err("Viewport recovery is restricted to the main window".into());
    }
    if ![width, height, dpr]
        .iter()
        .all(|n| n.is_finite() && *n > 0.0)
        || window.is_minimized().map_err(|e| e.to_string())?
    {
        return Ok(false);
    }
    let size = window.inner_size().map_err(|e| e.to_string())?;
    if size.width == 0
        || size.height == 0
        || ((width * dpr - size.width as f64).abs() <= 3.0
            && (height * dpr - size.height as f64).abs() <= 3.0)
    {
        return Ok(false);
    }

    #[cfg(windows)]
    {
        use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
        use windows::{core::w, Win32::Foundation::RECT};
        let target = window.clone();
        window
            .with_webview(move |webview| unsafe {
                let controller = webview.controller();
                let core = match controller.CoreWebView2() {
                    Ok(core) => core,
                    Err(error) => {
                        eprintln!("[viewport] controller: {error}");
                        return;
                    }
                };
                let completed = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |result, _| {
                        result?;
                        // Read the current native bounds after CDP completes, not a stale
                        // snapshot from before a simultaneous maximize/DPI change.
                        if let Ok(size) = target.inner_size() {
                            if size.width > 1
                                && size.height > 0
                                && !target.is_minimized().unwrap_or(true)
                            {
                                let bounds = RECT {
                                    left: 0,
                                    top: 0,
                                    right: size.width as i32,
                                    bottom: size.height as i32,
                                };
                                // WebView2 may retain the emulated backing surface even
                                // after clearDeviceMetricsOverride. Force its bounds to
                                // update without resizing or moving the native window.
                                controller.SetBounds(RECT {
                                    right: bounds.right - 1,
                                    ..bounds
                                })?;
                                controller.SetBounds(bounds)?;
                            }
                        }
                        Ok(())
                    },
                ));
                // CDP's clear is a no-op when THIS debugger session has never
                // enabled emulation. Claim native/default metrics first, then
                // clear them in the same session; the offending probe can be a
                // different session or already disconnected.
                let clear_core = core.clone();
                let claimed = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |result, _| {
                        result?;
                        clear_core.CallDevToolsProtocolMethod(
                            w!("Emulation.clearDeviceMetricsOverride"),
                            w!("{}"),
                            &completed,
                        )
                    },
                ));
                if let Err(error) = core.CallDevToolsProtocolMethod(
                    w!("Emulation.setDeviceMetricsOverride"),
                    w!(r#"{"width":0,"height":0,"deviceScaleFactor":0,"mobile":false}"#),
                    &claimed,
                ) {
                    eprintln!("[viewport] reset emulation: {error}");
                }
            })
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }
    #[cfg(not(windows))]
    Ok(false)
}
