"""Windows acceptance check using Task Scheduler and a disposable Cargo client."""
import hashlib
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path


HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)
TOOLS = Path(__file__).resolve().parent
POWERSHELL = ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]
TERMINAL = {"running", "rolled_back", "failed"}


def run(args, cwd=None):
    result = subprocess.run(args, cwd=cwd, capture_output=True, text=True, errors="replace",
                            creationflags=HIDDEN, timeout=60)
    if result.returncode:
        raise RuntimeError(result.stderr or result.stdout)
    return result.stdout


def read_json(path):
    try:
        return json.loads(path.read_text(encoding="utf-8-sig"))
    # Windows can briefly deny a new read handle during atomic report replacement.
    except (FileNotFoundError, PermissionError, json.JSONDecodeError):
        return {}


def wait_for(probe, label, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {label}")


def report(path, statuses=TERMINAL, timeout=60):
    def check():
        state = read_json(path)
        if state.get("status") in statuses:
            return state
        if state.get("status") in TERMINAL:
            raise AssertionError(state)
    return wait_for(check, str(path), timeout)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


def verify_pong(state):
    with socket.create_connection(("127.0.0.1", state["bridgePort"]), timeout=2) as conn:
        conn.sendall(b'{"type":"ping"}\n')
        with conn.makefile("rb") as stream:
            pong = json.loads(stream.readline(4096))
    assert pong["type"] == "pong" and pong.get("payload", pong)["pid"] == state["pid"], (pong, state)


def exercise(root):
    tooling = root / "tools"
    tooling.mkdir()
    launcher = tooling / "start-linger-independent.ps1"
    for name in (launcher.name, "linger-hidden-worker.cs"):
        shutil.copy2(TOOLS / name, tooling)

    crate = root / "src-tauri"
    src = crate / "src"
    src.mkdir(parents=True)
    (crate / "Cargo.toml").write_text('[package]\nname="linger"\nversion="0.1.0"\nedition="2021"\n')
    (crate / "build.rs").write_text('''
fn main() {
    let gate = std::path::Path::new("hold-build");
    println!("cargo:rerun-if-changed=src/version.txt");
    for _ in 0..600 {
        if !gate.exists() { return; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("fixture build gate timed out");
}
''')
    main = src / "main.rs"
    shutil.copy2(TOOLS / "fixtures/linger-rebuild-client.rs", main)
    version = src / "version.txt"
    version.write_text("old")
    target = crate / "target"
    run(["cargo", "build", "--offline", "--release", "--target-dir", target], crate)
    live = target / "release" / "linger.exe"
    other = root / "other" / "linger.exe"
    other.parent.mkdir()
    shutil.copy2(live, other)
    shutil.copy2(live, live.parent / "log-holder.exe")
    port_file = root / "fixture bridge.port"
    original_hash = sha(live)
    gate = crate / "hold-build"
    reports = []
    processes = []

    def submit(dest, startup_timeout=12):
        receipt = json.loads(run([*POWERSHELL, launcher, "-Executable", live, "-Restart", "-Rebuild",
                                  "-ReportPath", dest, "-BridgePortFile", port_file,
                                  "-StartupTimeoutSeconds", str(startup_timeout)]))
        actual = Path(receipt["reportPath"])
        reports.append(actual)
        assert receipt["status"] == "dispatched"
        return actual

    def dispatch(label, startup_timeout=12):
        dest = root / label / "status.json"
        assert submit(dest, startup_timeout) == dest
        return report(dest)

    try:
        for image in (live, other):
            discovery = port_file if image == live else other.parent / "decoy.port"
            process = subprocess.Popen([image], env={**os.environ, "LINGER_BRIDGE_PORT_FILE": str(discovery)},
                                       creationflags=HIDDEN)
            processes.append(process)
            wait_for(lambda: (image.parent / f"{process.pid}.started").exists(), "fixture startup")
        old, decoy = processes
        gate.touch()
        version.write_text("new")
        # Keep the calling shell alive after dispatch so its entire process tree
        # can be terminated while Cargo is still building in the scheduled task.
        caller = root / "session.ps1"
        caller.write_text('param($Launcher, $Image, $Receipt)\n$ErrorActionPreference = "Stop"\n'
                          '& $Launcher -Executable $Image -Restart -Rebuild | '
                          'Set-Content -LiteralPath $Receipt -Encoding UTF8\n'
                          'Start-Sleep -Seconds 120\n')
        receipt = root / "receipt.json"
        origin = subprocess.Popen([*POWERSHELL, caller, launcher, live, receipt],
                                  stdout=subprocess.DEVNULL, creationflags=HIDDEN,
                                  env={**os.environ, "LINGER_BRIDGE_PORT_FILE": str(port_file)})
        processes.append(origin)
        dispatched = wait_for(lambda: read_json(receipt), "independent dispatch")
        assert dispatched["status"] == "dispatched"
        success_report = Path(dispatched["reportPath"])
        reports.append(success_report)
        report(success_report, {"building"})
        assert old.poll() is None and sha(live) == original_hash
        duplicate = dispatch("duplicate")
        assert duplicate["status"] == "failed" and "already in progress" in duplicate["error"], duplicate
        retry_report = submit(success_report)
        assert retry_report != success_report
        retry = report(retry_report)
        assert retry["status"] == "failed" and "already in progress" in retry["error"], retry
        assert retry["taskName"] != dispatched["taskName"]
        first = read_json(success_report)
        assert first["status"] == "building" and first["taskName"] == dispatched["taskName"], first
        assert origin.poll() is None
        run(["taskkill.exe", "/PID", str(origin.pid), "/T", "/F"])
        origin.wait(timeout=5)
        gate.unlink()
        success = report(success_report)
        assert success["status"] == "running" and success["buildExitCode"] == 0, success
        assert old.wait(timeout=5) is not None and success["previousPids"] == [old.pid]
        assert success["previousSha256"] == original_hash
        assert success["candidateSha256"] == success["executableSha256"] == sha(live) != original_hash
        verify_pong(success)
        new_pid = success["pid"]
        assert (live.parent / f"{new_pid}.started").read_text() == "new"

        restored_pid = new_pid
        for scenario in ("crash", "late-crash", "wrong-pid", "inherited-logs"):
            version.write_text(scenario)
            if scenario == "late-crash":
                (live.parent / "legacy-pong").touch()
            else:
                (live.parent / "legacy-pong").unlink(missing_ok=True)
            dest = submit(root / scenario / "status.json", startup_timeout=5)
            if scenario == "inherited-logs":
                wait_for(lambda: (live.parent / "holder.pid").exists(), "inherited log handle")
            rollback = report(dest, timeout=12 if scenario == "inherited-logs" else 60)
            assert rollback["status"] == "rolled_back" and rollback["previousPids"] == [restored_pid], rollback
            if scenario == "inherited-logs":
                assert not (live.parent / "holder.done").exists(), "Rollback waited for the descendant"
                (live.parent / "release-holder").touch()
                wait_for(lambda: (live.parent / "holder.done").exists(), "log holder exit")
            if scenario == "wrong-pid":
                assert (live.parent / "wrong-pong-sent").exists() and "did not confirm PID" in rollback["error"]
            else:
                assert "29" in rollback["error"], rollback
            assert rollback["candidateSha256"] != rollback["executableSha256"]
            restored_pid = rollback["pid"]
            verify_pong(rollback)
            assert (live.parent / f"{restored_pid}.started").read_text() == "new"
            assert rollback["executableSha256"] == sha(live) == success["executableSha256"]

        moved = root / "preflight" / "linger.exe"
        moved.parent.mkdir()
        shutil.copy2(live, moved)
        preflight_report = moved.parent / "status.json"
        reports.append(preflight_report)
        worker_host = next(success_report.parent.glob("linger-hidden-worker-*.exe"))
        run([*POWERSHELL, TOOLS / "fixtures/linger-rebuild-worker-preflight.ps1",
             launcher, worker_host, moved, preflight_report])
        early = report(preflight_report)
        assert early["status"] == "failed" and "existing linger.exe" in early["error"], early

        main.write_text('compile_error!("fixture compile failure");')
        failed = dispatch("compile-error")
        assert failed["status"] == "failed" and failed["buildExitCode"] != 0, failed
        assert "fixture compile failure" in Path(failed["buildLog"]).read_text(encoding="utf-8")
        assert sha(live) == success["executableSha256"] and decoy.poll() is None
        running = run(["tasklist.exe", "/FI", f"PID eq {restored_pid}", "/FO", "CSV", "/NH"])
        assert f'"{restored_pid}"' in running and "linger.exe" in running.lower(), running
        print("PASS: caller exit, build and bridge PID, duplicate/shared report ownership, "
              "immediate/delayed crash, wrong pong PID, inherited log handles, failed worker preflight, "
              "rollback SHA-256, compile failure and other-instance isolation")
    finally:
        gate.unlink(missing_ok=True)
        (live.parent / "release-holder").touch()
        for image in (live, other):
            (image.parent / "finish").touch()
        for proc in processes:
            if proc.poll() is None and proc.args[0] == "powershell.exe":
                proc.kill()
            proc.wait(timeout=10)
        # Registered tasks and their owners outlive the invoking shell. Let every
        # dispatched worker observe the fixture shutdown before removing its files.
        for dest in reports:
            if dest.is_file():
                state = report(dest)
                worker = state.get("workerPid")
                if worker:
                    run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                         f"Get-Process -Id {int(worker)} -ErrorAction SilentlyContinue | "
                         "ForEach-Object { if (-not $_.WaitForExit(15000)) { throw 'Worker still running' } }; exit 0"])


if __name__ == "__main__":
    if os.name != "nt":
        raise SystemExit("This check requires Windows Task Scheduler.")
    with tempfile.TemporaryDirectory(prefix="linger rebuild fixture ") as tmp:
        exercise(Path(tmp))
