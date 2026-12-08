//! Isolated native chrome check: real window APIs, fixture business responses.
//! Never initializes the app store, bridge, account adapters or chat transports.
#[path = "../src/window_chrome.rs"]
mod window_chrome;

fn main() {
    let fixture = std::env::args().nth(1).expect("Pass the native fixture JS file");
    let fixture = std::path::PathBuf::from(fixture);
    let init = std::fs::read_to_string(&fixture).expect("Read native fixture");
    let responses: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixture.with_extension("json"))
            .expect("Read native fixture responses"),
    ).expect("Parse native fixture responses");
    let mut context = tauri::generate_context!();
    context.config_mut().identifier = "com.linger.windows-chrome-check".into();
    tauri::Builder::default()
        .invoke_handler(move |invoke| {
            let response = responses.get(invoke.message.command())
                .cloned().unwrap_or(serde_json::Value::Null);
            invoke.resolver.resolve(response);
            true
        })
        .setup(move |app| {
            let builder = tauri::WebviewWindowBuilder::new(
                app,
                "linger-authorized-main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("Linger — isolated chrome check")
            .inner_size(1000.0, 650.0)
            .initialization_script(&init);
            window_chrome::configure(builder).build()?;
            Ok(())
        })
        .run(context)
        .expect("Run isolated native chrome check");
}
