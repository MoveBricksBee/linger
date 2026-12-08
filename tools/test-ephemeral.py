#!/usr/bin/env python3
"""Run a Linger Rust test command with disposable Cargo build artifacts."""

import argparse
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parent.parent
MANIFESTS = {
    "main": "src-tauri/Cargo.toml",
    "core": "tools/session-autonomy-core/Cargo.toml",
}
WINDOWS = os.name == "nt"
NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def stop_test(process):
    if WINDOWS:
        stopped = subprocess.run(
            ["taskkill", "/pid", str(process.pid), "/t", "/f"],
            creationflags=NO_WINDOW,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if stopped.returncode and process.poll() is None:
            process.kill()
    else:
        try:
            os.killpg(process.pid, signal.SIGTERM)
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                process.poll()
                try:
                    os.killpg(process.pid, 0)
                except PermissionError:
                    # macOS can report EPERM while an exiting group drains.
                    pass
                time.sleep(0.05)
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except PermissionError:
                if process.poll() is None:
                    process.kill()
        except ProcessLookupError:
            pass
    process.wait()


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        usage="%(prog)s {main,core} [CARGO TEST OPTIONS] [-- TEST OPTIONS]",
        epilog="Example: %(prog)s main -j 2 client_account -- --nocapture",
    )
    parser.add_argument("project", choices=MANIFESTS)
    parser.add_argument("cargo_args", nargs=argparse.REMAINDER)
    args = parser.parse_args()

    cargo_args = args.cargo_args
    if "--" in cargo_args:
        cargo_args = cargo_args[:cargo_args.index("--")]
    controlled_options = {"--target-dir", "--manifest-path", "--config"}
    if any(arg.partition("=")[0] in controlled_options for arg in cargo_args):
        parser.error("the test entry point controls the manifest and build directories")

    interrupted = None

    def remember_signal(signum, _frame):
        nonlocal interrupted
        if interrupted is None:
            interrupted = signum

    signal.signal(signal.SIGINT, remember_signal)
    signal.signal(signal.SIGTERM, remember_signal)

    with tempfile.TemporaryDirectory(prefix=f"linger-cargo-{args.project}-") as build_dir:
        print(f"Temporary Cargo directory: {build_dir}", file=sys.stderr, flush=True)
        # Some Cargo versions can store intermediate artifacts separately.
        env = {
            **os.environ,
            "CARGO_TARGET_DIR": build_dir,
            "CARGO_BUILD_BUILD_DIR": build_dir,
        }
        try:
            with subprocess.Popen(
                [
                    "cargo", "test", "--locked",
                    "--manifest-path", str(ROOT / MANIFESTS[args.project]),
                    "--target-dir", build_dir,
                    *args.cargo_args,
                ],
                cwd=ROOT,
                env=env,
                start_new_session=not WINDOWS,
                creationflags=NO_WINDOW,
            ) as process:
                while interrupted is None:
                    try:
                        code = process.wait(timeout=0.2)
                    except subprocess.TimeoutExpired:
                        continue
                    if interrupted is None:
                        return code if code >= 0 else 128 - code
                stop_test(process)
                return 128 + interrupted
        except FileNotFoundError as error:
            print(error, file=sys.stderr)
            return 127


if __name__ == "__main__":
    sys.exit(main())
