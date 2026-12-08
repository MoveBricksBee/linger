"""One-shot, offline desktop startup probe; never submits a model task."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.dont_write_bytecode = True
from dev_team_windows_sandbox import OwnedSandbox, clean_environment


REPO = Path(__file__).resolve().parent.parent


def long_path(file):
    value = str(Path(file).resolve())
    return value if value.startswith("\\\\?\\") else "\\\\?\\" + value


def observe(port):
    code = "require('./tools/dev-team-chatgpt-preflight.cjs').observe(Number(process.argv[1])).then(x=>process.stdout.write(JSON.stringify(x))).catch(()=>process.exit(1))"
    result = subprocess.run([shutil.which("node"), "-e", code, str(port)], cwd=REPO,
                            capture_output=True, text=True, encoding="utf-8", timeout=20, creationflags=0x08000000)
    if result.returncode:
        raise RuntimeError("desktop_metadata_unavailable:" + str(port))
    return json.loads(result.stdout)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    executable = Path(args.exe).resolve(strict=True)
    if executable.name.lower() != "chatgpt.exe":
        raise RuntimeError("chatgpt_executable_required")
    output = Path(args.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="client-", dir=output))
    payload, writable = root / "payload", root / "writable"
    writable.mkdir()
    report = {"status": "pending", "certified": False, "scope": "offline_native_startup_only",
              "root": str(root), "modelPromptsSent": 0, "sessionsCreated": 0,
              "profile": "windows-native-appcontainer-job", "network": "none"}
    protected = [Path.home() / ".codex/config.toml", Path.home() / ".codex/auth.json"]

    def hashes():
        return {str(file): hashlib.sha256(file.read_bytes()).hexdigest() if file.exists() else None for file in protected}

    sandbox = None
    before_hashes = hashes()
    try:
        report["primaryBefore"] = observe(9334)
        # Frozen copy: no ACL edits to the installed app and no user data copied.
        shutil.copytree(long_path(executable.parent), long_path(payload), symlinks=True)
        inventory_root = Path(long_path(payload))
        if any(file.is_symlink() or file.is_junction() for file in inventory_root.rglob("*")):
            raise RuntimeError("client_payload_reparse_point_not_supported")
        snapshot = {str(file.relative_to(inventory_root)).replace('\\', '/'): hashlib.sha256(file.read_bytes()).hexdigest()
                    for file in sorted(inventory_root.rglob("*")) if file.is_file()}
        report["payloadFiles"] = len(snapshot)
        report["payloadManifestSha256"] = hashlib.sha256(json.dumps(snapshot, sort_keys=True).encode()).hexdigest()
        (root / "payload-manifest.json").write_text(json.dumps(snapshot, indent=2) + "\n", encoding="utf-8")
        sandbox = OwnedSandbox()
        sandbox.grant_owned_paths(root, read_write=[writable], read_only=[payload])
        env = clean_environment(writable)
        work = writable / "work"
        work.mkdir()
        (Path(env["CODEX_HOME"]) / "config.toml").write_text(
            'sandbox_mode = "read-only"\napproval_policy = "never"\nweb_search = "disabled"\n', encoding="utf-8")
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        report["cdpPort"] = port
        report["identity"] = sandbox.identity
        sandbox.start(payload / executable.name,
                      ["--remote-debugging-address=127.0.0.1", "--remote-debugging-port=" + str(port),
                       "--user-data-dir=" + env["CODEX_ELECTRON_USER_DATA_PATH"]],
                      work, env, read_write=[writable], read_only=[payload, Path(os.environ["SystemRoot"])])
        report["pid"] = sandbox.info.pid
        deadline = time.monotonic() + 40
        reached = False
        while time.monotonic() < deadline:
            if sandbox.wait(50):
                report["exitCode"] = sandbox.exit_code()
                break
            for host in ["127.0.0.1", "[::1]"]:
                try:
                    with urllib.request.urlopen("http://" + host + ":" + str(port) + "/json/list", timeout=0.3) as response:
                        pages = json.load(response)
                    if any(page.get("type") == "page" and page.get("url") == "app://-/index.html" for page in pages):
                        reached = True
                        break
                except Exception:
                    pass
            if reached:
                break
            time.sleep(0.15)
        report["ownedActiveProcesses"] = sandbox.active_processes()
        report["dedicatedDesktopEndpointObserved"] = reached
        report["freshNativeHomeHasFiles"] = any(Path(env["CODEX_HOME"]).iterdir())
        report["freshUserDataHasFiles"] = any(Path(env["CODEX_ELECTRON_USER_DATA_PATH"]).iterdir())
        if reached:
            report["isolatedDesktop"] = observe(port)
            report["status"] = "isolated_offline_desktop_observed_not_certified"
        else:
            raise RuntimeError("isolated_desktop_endpoint_not_ready")
    except Exception as error:
        report["status"] = "blocked_or_failed"
        report["error"] = str(error)[:1500]
    finally:
        if sandbox:
            report["cleanup"] = sandbox.close()
        report["primaryConfigurationUnchanged"] = hashes() == before_hashes
        try:
            report["primaryAfter"] = observe(9334)
            report["primaryViewportUnchanged"] = report["primaryBefore"]["ui"]["viewport"] == report["primaryAfter"]["ui"]["viewport"]
            report["primaryObservedMetadataStable"] = report["primaryBefore"] == report["primaryAfter"]
        except Exception:
            report["primaryAfterUnavailable"] = True
        report["reportPath"] = str(root / "report.json")
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({key: value for key, value in report.items() if key not in ["primaryBefore", "primaryAfter", "isolatedDesktop"]}))
    return 0 if report["status"] == "isolated_offline_desktop_observed_not_certified" else 1


if __name__ == "__main__":
    raise SystemExit(main())
