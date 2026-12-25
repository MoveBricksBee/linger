// Compile the real orchestration functions with deterministic platform I/O.
// Keep the extracted code verbatim so it exercises the same decisions as Tauri.
use std::{env, fs, path::PathBuf};
fn source(path: &str) -> String {
    let file = format!("../../src-tauri/src/{path}");
    println!("cargo:rerun-if-changed={file}");
    fs::read_to_string(file).unwrap()
}
fn function<'a>(src: &'a str, name: &str) -> &'a str {
    let start = src
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("missing {name}"));
    let end = src[start..].find("\n}").unwrap();
    &src[start..start + end + 2]
}
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Cursor quota parsing now shares the production RFC3339 parser.
    // Extract only these pure functions; the harness never reads Grok credentials.
    let parser = source("quota/grok_auth.rs");
    let dates = ["parse_rfc3339_ms", "days_from_civil", "parse_i32", "parse_u32"]
        .iter().map(|name| function(&parser, name)).collect::<Vec<_>>().join("\n");
    fs::write(out.join("quota_time.rs"), dates).unwrap();
    let runtime = source("workflows/runtime.rs");
    let mut body = String::new();
    for name in [
        "execution_checks",
        "correction_execution_bundle",
        "schedule_quota_backoff",
        "schedule_quota_exhausted",
        "run_quota_probe",
        "native_turn_with_failure",
    ] {
        body.push_str("pub(super) ");
        body.push_str(function(&runtime, name));
        body.push('\n');
    }
    fs::write(out.join("runtime.rs"), body).unwrap();
    let claude = source("client_accounts/claude.rs");
    let mut signal = String::new();
    for name in [
        "normalize_reset_ms",
        "sanitize_reason_token",
        "rate_limit_from_update",
        "exhausted_error",
    ] {
        signal.push_str("pub(super) ");
        signal.push_str(function(&claude, name));
        signal.push('\n');
    }
    fs::write(out.join("claude.rs"), signal).unwrap();

    fs::write(
        out.join("identity.rs"),
        format!(
            "pub {}",
            function(&source("cursor_identity.rs"), "looks_like_composer_id")
        ),
    )
    .unwrap();
    let desktop = source("workflows/desktop_clients.rs");
    let mut cursor = String::new();
    for name in [
        "exchange",
        "cursor_quota_error_code",
        "cursor_quota_failure",
    ] {
        cursor.push_str(function(&desktop, name));
        cursor.push('\n');
    }
    let watcher = function(&desktop, "watch");
    let start = watcher.find("let native = db.").unwrap();
    let start = start + watcher[start..].find(';').unwrap() + 1;
    let end = watcher[start..].find("\n            },").unwrap() + start;
    cursor.push_str("fn observe(run:&WorkflowRun,a:&StepAttempt,native:Native,status:Value,store:Option<String>)->Option<(bool,VisibleTurn)>{");
    cursor.push_str(&watcher[start..end]);
    cursor.push('}');
    fs::write(out.join("cursor.rs"), cursor).unwrap();

    let acp = source("platforms/acp_cli.rs");
    let end = acp
        .find("crate::workflows::runtime::native_latest_with_failure")
        .unwrap();
    let flush = "rt.flush_phone(&linger_id);";
    let start = acp[..end].rfind(flush).unwrap() + flush.len();
    fs::write(
        out.join("notification.rs"),
        format!("{{ {} failure }}", &acp[start..end]),
    )
    .unwrap();

    let grok = source("platforms/grok.rs");
    let start = grok.find("fn wait_prompt_observing(").unwrap();
    let end = start + grok[start..].find("\n    }").unwrap() + 6;
    fs::write(
        out.join("grok.rs"),
        format!("impl Grok {{ {} }}", &grok[start..end]),
    )
    .unwrap();
    let managed = source("client_accounts/managed.rs");
    fs::write(
        out.join("creation.rs"),
        function(&managed, "profile_for_creation"),
    )
    .unwrap();
}
