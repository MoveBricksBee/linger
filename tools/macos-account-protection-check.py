#!/usr/bin/env python3
"""Real macOS Keychain smoke with disposable data; no UI or production tokens.

Compiles the current production AES/protection functions verbatim into an ad hoc
signed helper. Destructive cases use explicit kSecUseKeychain/kSecMatchSearchList
adapters. A unique synthetic default-keychain entry also checks unscoped APIs.
This is not Developer ID signed Linger/interactive authorization acceptance.
"""
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile


def run(args, **kwargs):
    return subprocess.run(args, check=True, text=True, capture_output=True, **kwargs)


def main():
    if platform.system() != "Darwin":
        raise SystemExit("macOS required")
    root = Path(__file__).resolve().parents[1]
    out = Path(tempfile.mkdtemp(prefix="linger-keychain-check-"))
    (out / "src").mkdir()
    source = (root / "src-tauri/src/account_vault.rs").read_text()
    start = source.index('#[cfg(target_os = "macos")]\nstruct KeychainProtection')
    end = source.index('#[cfg(windows)]\nstruct DpapiProtection', start)
    section = source[start:end]
    trait = source[source.index("trait Protection:"):source.index("pub struct AccountVault")]
    (out / "src/production.rs").write_text("use std::path::Path;\n" + trait + section)
    shutil.copyfile(root / "tools/fixtures/macos-account-protection.rs", out / "src/main.rs")
    (out / "Cargo.toml").write_text('''[package]
name="linger-keychain-check"
version="0.0.0"
edition="2021"
[dependencies]
security-framework="=3.7.0"
security-framework-sys="=2.17.0"
core-foundation="0.10"
p256={version="0.13",features=["ecdh","ecdsa"]}
aes-gcm="0.10"
sha2="0.10"
[profile.dev]
opt-level=1
[profile.dev.package."*"]
opt-level=3
''')
    cargo = shutil.which("cargo") or str(Path.home() / ".cargo/bin/cargo")
    env = dict(os.environ, CARGO_TARGET_DIR=str(root / "src-tauri/target"))
    env.pop("LINGER_TEST_KEYCHAIN", None)
    before = {kind: run(["security", kind, "-d", "user"]).stdout
              for kind in ["list-keychains", "default-keychain"]}
    report = {"platform": platform.platform(), "productionSectionSha256": hashlib.sha256(section.encode()).hexdigest(),
              "signing": "ad-hoc helper, not signed Linger release", "checks": [], "passed": False,
              "interactiveAuthorizationTested": False, "productionVaultAccessed": False}
    print(f"evidence: {out}", flush=True)
    try:
        build = run([cargo, "build", "--offline", "--manifest-path", str(out / "Cargo.toml")], env=env, timeout=180)
        (out / "build.log").write_text(build.stderr)
        owner = out / "owner"
        foreign = out / "foreign"
        for name, binary in [("owner", owner), ("foreign", foreign)]:
            shutil.copyfile(root / "src-tauri/target/debug/linger-keychain-check", binary)
            binary.chmod(0o700)
            run(["codesign", "--force", "--sign", "-", "--identifier", "com.linger.keychain-fixture." + name, str(binary)])
        for args, testenv in [
            ([str(owner), "default", str(out / "default-vault")], env),
            ([str(owner), "isolated", str(out / "isolated-vault"), str(foreign)],
             dict(env, LINGER_TEST_KEYCHAIN=str(out / "fixture.keychain"))),
        ]:
            result = subprocess.run(args, text=True, capture_output=True, env=testenv, timeout=45)
            report["checks"].extend(result.stdout.splitlines())
            (out / (args[1] + ".log")).write_text(result.stdout + result.stderr)
            result.check_returncode()
        report["passed"] = True
    finally:
        after = {kind: run(["security", kind, "-d", "user"]).stdout for kind in before}
        report["userKeychainConfigurationUnchanged"] = before == after
        report["passed"] = report["passed"] and before == after
        (out / "result.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
        print(json.dumps(report, ensure_ascii=False, indent=2), flush=True)
    if not report["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
