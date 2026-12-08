"""macOS: an abrupt private Linger exit drains a setsid writer and permits recovery."""
import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from importlib.util import module_from_spec, spec_from_file_location


def load(name):
    spec = spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(binary):
    assert sys.platform == "darwin"
    helpers = load("chatgpt-dual-transport-live-check")
    native = load("session-autonomy-host-smoke")
    sdk = load("chatgpt-dual-transport-fault-smoke")
    helpers.stripped_environment()
    node = Path(shutil.which("node")).resolve()
    os.environ["LINGER_TEST_NATIVE_EXECUTABLE"] = str(node)
    with tempfile.TemporaryDirectory(prefix="linger-drain-crash-", dir="/tmp") as temp:
        root = Path(temp).resolve()
        os.environ["CODEX_HOME"] = str(root / "codex-home")
        cwd = root / "project"
        cwd.mkdir()
        script = sdk.FAKE_SDK.replace('case "initialize":', 'case "initialize":detachedWriter("crash");')
        (cwd / "app-server").write_text(native.DETACHED_WRITER + script)
        (cwd / "case.json").write_text('{"mode":"complete"}')
        sentinel = subprocess.Popen([node, "-e", "setInterval(()=>{},1000)"])
        host = None
        try:
            host = helpers.Host(binary, root / "profile", root / "host.log")
            sid = host.call("create", cwd=str(cwd), transport="silent")["sessionId"]
            host.call("prepare", sessionId=sid)
            pulse = helpers.wait_until(lambda: next(iter(root.glob("crash-*.pulse")), None),
                                       timeout=10, label="setsid child started writing")
            writer = int(pulse.with_suffix(".pid").read_text())
            os.kill(writer, 0)
            before = helpers.row_of(host.state(sid), sid)
            assert before["chatgptNativeOwnedJobName"].startswith("MacLingerWriter-v1:")
            token = host.control["token"]
            host.process.kill()  # Do not stop its process group or the launchd job.
            host.process.wait(timeout=5)
            host.close()
            host = None

            def gone():
                try:
                    os.kill(writer, 0)
                    return False
                except ProcessLookupError:
                    return True

            helpers.wait_until(gone, timeout=10, label="detached writer stopped after host SIGKILL")
            size = pulse.stat().st_size
            time.sleep(.35)
            assert pulse.stat().st_size == size and sentinel.poll() is None
            host = helpers.Host(binary, root / "profile", root / "reopened.log", previous_token=token)
            after = host.call("prepare", sessionId=sid)
            assert before["chatgptThreadId"] == after["threadId"]
            print(json.dumps({"ok": True, "hostKilled": True, "detachedWriterStopped": True,
                              "unrelatedProcessAlive": True, "originalThreadReopened": True,
                              "modelCalls": 0}))
        finally:
            if host:
                host.close()
            sentinel.terminate()
            sentinel.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    run(parser.parse_args().binary.resolve())
