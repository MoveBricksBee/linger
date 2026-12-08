fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        build_native_owner_host();
    }
    println!("cargo:rerun-if-changed=../frontend");
    println!("cargo:rerun-if-changed=../tools/prepare-frontend.cjs");
    for input in [
        "package.json",
        "package-lock.json",
        ".npmrc",
        "monaco-entry.mjs",
        "setup-monaco.mjs",
    ] {
        println!("cargo:rerun-if-changed=../tools/frontend-runtime/{input}");
    }
    // Fresh clones and isolated worktrees prepare their own runtime. The script
    // verifies content hashes and skips npm/network access when already current.
    // A shared target directory may reuse this executable after a worktree move.
    // Cargo supplies the current package location when running the build script.
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("Cargo must provide the current CARGO_MANIFEST_DIR");
    let script = std::path::Path::new(&manifest_dir).join("../tools/prepare-frontend.cjs");
    let mut preparation = std::process::Command::new("node");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        preparation.creation_flags(0x0800_0000);
    }
    let status = preparation
        .arg(&script)
        .status()
        .expect("Frontend preparation needs Node.js 20+ with npm installed and node on PATH. Run node tools/prepare-frontend.cjs from the project root for diagnostics.");
    assert!(status.success(), "Frontend preparation failed. Run node tools/prepare-frontend.cjs from the project root for diagnostics.");
    for asset in [
        "monaco-editor-D3yOdVLr.js",
        "monaco-editor-D3yOdVLr.css",
        "setupMonaco-CNV-bOx1.js",
        "editor.main-B7eWfbW1.js",
        "editor.worker-Dpt_xPrs.js",
        "css.worker-DyDu5ynT.js",
        "html.worker-IWNXhnIC.js",
        "json.worker-c4h5s80L.js",
        "ts.worker-BwM5Ha3L.js",
    ] {
        let path = std::path::Path::new("../frontend/assets").join(asset);
        assert!(
            std::fs::metadata(&path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false),
            "Missing frontend runtime asset after preparation: {}. Run node tools/prepare-frontend.cjs --force from the project root.",
            path.display()
        );
    }
    tauri_build::build()
}

fn build_native_owner_host() {
    let source = "src/platforms/chatgpt_native/native_owner_host.rs";
    println!("cargo:rerun-if-changed={source}");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("native-owner-host.exe");
    let mut command = std::process::Command::new(std::env::var_os("RUSTC").unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    if let Some(linker) = std::env::var_os("RUSTC_LINKER") {
        let mut flag = std::ffi::OsString::from("linker=");
        flag.push(linker);
        command.arg("-C").arg(flag);
    }
    let status = command.args(["--edition=2021", "-C", "opt-level=s", "-C", "panic=abort", "--target"])
        .arg(std::env::var_os("TARGET").unwrap()).arg(source).arg("-o").arg(out)
        .status().expect("compile the Windows silent-session guardian");
    assert!(status.success(), "Windows silent-session guardian compilation failed");
}
