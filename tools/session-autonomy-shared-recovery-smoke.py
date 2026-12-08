"""Run the macOS desktop-owner recovery path on a private Tauri profile and IPC socket."""
import argparse
from contextlib import suppress
import importlib.util
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import uuid
from pathlib import Path


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(binary):
    host_tools = load("chatgpt-dual-transport-live-check")
    fixture = load("chatgpt-shared-owner-smoke")
    autonomy = load("session-autonomy-host-smoke")
    host_tools.stripped_environment()
    node = Path(shutil.which("node")).resolve()
    with tempfile.TemporaryDirectory(prefix="linger-owner-", dir="/tmp") as tmp:
        root = Path(tmp).resolve()
        project = root / "project"
        project.mkdir()
        codex_home = root / "codex"
        endpoint = codex_home / "ipc" / "ipc.sock"
        endpoint.parent.mkdir(parents=True)
        bundle = root / "Fixture.app" / "Contents"
        desktop = bundle / "MacOS" / "ChatGPT"
        desktop.parent.mkdir(parents=True)
        desktop.touch()
        bundled = bundle / "Resources" / "cua_node" / "bin" / "node"
        bundled.parent.mkdir(parents=True)
        bundled.symlink_to(node)
        thread, sid, token = str(uuid.uuid4()), "chatgpt-shared-recovery", uuid.uuid4().hex
        profile = root / "profile"
        profile.mkdir()
        (profile / "control.json").write_text(json.dumps({"token": token}))
        row = {"id": sid, "title": "Recovery fixture", "workspace": str(project),
               "workspace_source": "authoritative", "platform": "chatgpt", "draft": False,
               "chatgptTransport": "desktop", "chatgptThreadId": thread, "pageThreadId": thread,
               "messages": []}
        (profile / "sessions.json").write_text(json.dumps({"sessions": [row], "activeSessionId": sid}))
        settings = {"model": "fixture", "effort": "low", "serviceTier": "default",
                    "activePermissionProfile": {"id": ":danger-full-access", "extends": None},
                    "approvalPolicy": "never", "sandboxPolicy": {"type": "dangerFullAccess"}}
        state = {"thread": thread, "mode": "offline", "settings": settings, "active": False, "turns": []}
        owner_state = project / "owner-state.json"
        owner_state.write_text(json.dumps(state))
        owner_script = fixture.OWNER.replace(
            "s.turns.unshift(turn);save(s);",
            "if(s.mode==='lost-ack'){s.active=true;turn.status='inProgress';}s.turns.unshift(turn);save(s);",
        )
        (root / "owner.cjs").write_text(owner_script)
        sdk = fixture.SDK.replace("result={account:{type:'chatgpt'}}", "result={account:{type:'chatgpt'},userId:'fixture-user-a'}").replace(
            "if(r.method==='thread/resume')return",
            "if(r.method==='thread/resume' && s().mode==='offline'){"
            "try{fs.unlinkSync(require('path').join(process.env.CODEX_HOME,'ipc/ipc.sock'));}catch{}}\n"
            "if(r.method==='account/rateLimits/read')result={accountId:'fixture-account'};\n"
            "if(r.method==='thread/resume')return",
        )
        (project / "app-server").write_text(sdk)
        os.environ.update(PATH="/usr/bin:/bin:/usr/sbin:/sbin", CODEX_HOME=str(codex_home),
                          LINGER_CHATGPT_EXE=str(desktop), LINGER_TEST_NATIVE_EXECUTABLE=str(node))
        os.environ.pop("LINGER_TEST_SHARED_OWNER_PIPE", None)
        owner = None
        host = None

        def start_owner():
            ready = project / "owner-ready.json"
            for stale in (ready, endpoint):
                with suppress(FileNotFoundError):
                    stale.unlink()
            child = subprocess.Popen([node, root / "owner.cjs", project, endpoint], stdout=log, stderr=log,
                                     creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))

            def listening():
                if child.poll() is not None:
                    raise RuntimeError(f"isolated shared owner exited with {child.returncode}")
                return ready.exists()

            try:
                host_tools.wait_until(listening, timeout=5, label="isolated shared owner")
            except BaseException:
                if child.poll() is None:
                    child.terminate()
                child.wait(timeout=5)
                raise
            return child

        def api(body):
            body = autonomy.with_registration_scope(api, body)
            status, value = host_tools.api(host.origin, "/session-autonomy", body, host.control["token"])
            assert status == 200, (status, value)
            return value

        def view():
            return api({"action": "status", "sessionId": sid})["goals"][0]

        def calls(name):
            path = project / "owner.jsonl"
            return [item for item in map(json.loads, path.read_text().splitlines())
                    if item["method"] == name] if path.exists() else []

        with (root / "owner.log").open("ab") as log:
            try:
                owner = start_owner()
                host = host_tools.Host(binary, profile, root / "host.log", previous_token=token)
                status, response = host_tools.api(host.origin, "/session-autonomy/quota-fixture", {
                    "accountId": "fixture-account", "userId": "fixture-user-a", "refreshAtRead": True, "error": None,
                    "primary": {"usedPercent": 0, "resetsAt": 0}, "secondary": None, "rawLimits": {},
                }, host.control["token"])
                assert status == 200, (status, response)
                enrolled = api({"action": "enroll", "operationId": "attach-fixture", "sessionId": sid,
                                "requirement": "Run the isolated recovery fixture."})["goals"][0]
                host_tools.wait_until(lambda: "本次未发送" in view()["runtime"]["message"],
                                      timeout=20, label="known no-send after owner disconnect")
                waiting = view()
                assert waiting["goal"]["phase"] == "attaching", waiting
                assert not waiting["unresolvedDeliveries"] and waiting["goal"]["rounds_used"] == 0
                assert not calls("thread-follower-start-turn")
                frame = host.state(sid)
                assert next(v for v in frame["sessions"] if v["id"] == sid)["sessionAutonomyMode"] == "unattended"
                fixed = {"sessionId": sid, "enabled": True, "minutes": 30, "delaySeconds": 60}
                blocked = host.mobile("/api/busy-auto", fixed)
                assert blocked[0] == 400 and blocked[1]["error"] == "autonomy_auto_reply_not_ready", blocked
                with sqlite3.connect(f"{(profile / 'session_autonomy.db').as_uri()}?mode=ro", uri=True) as db:
                    assert not db.execute("SELECT 1 FROM claims WHERE owner=?", (enrolled["goal"]["id"],)).fetchone()
                api({"action": "control", "operationId": "switch-to-reply", "goalId": waiting["goal"]["id"],
                     "expectedRevision": waiting["goal"]["control_revision"],
                     "control": {"action": "set_mode", "mode": "auto_reply"}})
                ready = view()
                assert ready["legacyAutoReplyReady"] and host.mobile("/api/busy-auto", fixed)[0] == 200
                api({"action": "control", "operationId": "resume-goal", "goalId": ready["goal"]["id"],
                     "expectedRevision": ready["goal"]["control_revision"], "control": {"action": "resume"}})
                host_tools.wait_until(lambda: "本次未发送" in view()["runtime"]["message"],
                                      timeout=20, label="same goal resumes while owner is offline")
                assert not calls("thread-follower-start-turn")
                owner.terminate()
                owner.wait(timeout=5)
                state["mode"] = "lost-ack"
                next_state = owner_state.with_suffix(".tmp")
                next_state.write_text(json.dumps(state))
                next_state.replace(owner_state)
                owner = start_owner()
                host_tools.wait_until(lambda: view()["goal"]["rounds_used"] == 1 and not view()["unresolvedDeliveries"],
                                      timeout=50, label="accepted original delivery after lost ACK")
                after = view()
                assert after["goal"]["id"] == enrolled["goal"]["id"]
                assert after["goal"]["thread_id"] == thread
                starts = calls("thread-follower-start-turn")
                assert len(starts) == 1 and starts[0]["params"]["conversationId"] == thread
                assert not calls("thread-follower-update-thread-settings")

                # The original turn did not report completion. Allow one
                # follow-up, then lose that ACK too; a third dispatch is a bug.
                def finish_fixture_turn():
                    current = json.loads(owner_state.read_text())
                    current["active"] = False
                    current["turns"][0]["status"] = "completed"
                    temporary = owner_state.with_suffix(".tmp")
                    temporary.write_text(json.dumps(current))
                    temporary.replace(owner_state)

                finish_fixture_turn()
                host_tools.wait_until(lambda: view()["goal"]["rounds_used"] == 2 and not view()["unresolvedDeliveries"],
                                      timeout=25, label="accepted single missing-report prompt")
                finish_fixture_turn()
                host_tools.wait_until(lambda: view()["goal"]["phase"] == "needs_input",
                                      timeout=20, label="missing report stops after one prompt")
                assert len(calls("thread-follower-start-turn")) == 2
                assert view()["goal"]["rounds_used"] == 2
                finished = view()["goal"]
                api({"action": "control", "operationId": "shared-after-send-to-reply",
                     "goalId": finished["id"], "expectedRevision": finished["control_revision"],
                     "control": {"action": "set_mode", "mode": "auto_reply"}})
                host_tools.wait_until(lambda: "Mac 完整重启" in view()["runtime"]["message"],
                                      timeout=15, label="same-boot shared writer keeps the project lock")
                assert not view()["legacyAutoReplyReady"]
                assert host.mobile("/api/busy-auto", fixed)[0] == 400
                token_after_close = host.control["token"]
                host.close()
                host = None
                # Inject a previous-boot stamp into the isolated fixture only.
                # The actual Mac and the production profile are untouched.
                session_file = profile / "sessions.json"
                saved = json.loads(session_file.read_text())
                target = next(v for v in saved["sessions"] if v["id"] == sid)
                assert target.get("chatgptNativeSharedWriterBoot")
                target["chatgptNativeSharedWriterBoot"] = str(uuid.uuid4())
                session_file.write_text(json.dumps(saved))
                with sqlite3.connect(str(profile / "session_autonomy.db")) as db:
                    db.execute("UPDATE runtime SET body=json_set(body,'$.nextWakeAtMs',0) WHERE goal=?",
                               (finished["id"],))
                host = host_tools.Host(binary, profile, root / "reopened.log", previous_token=token_after_close)
                host_tools.wait_until(lambda: view()["legacyAutoReplyReady"],
                                      timeout=20, label="shared previous-boot proof releases the original claim")
                assert view()["goal"]["rounds_used"] == 2
                assert len(calls("thread-follower-start-turn")) == 2
                print(json.dumps({"ok": True, "modelCalls": 0, "ownerReconnect": True,
                                  "lostAckReconciled": True, "roundsUsed": 2, "startCount": 2,
                                  "missingReportPromptLimited": True, "autoReplyHandoff": True,
                                  "sameBootSharedLock": True, "previousBootRecoveryFixture": True,
                                  "phoneMode": "unattended", "permissionsUnchanged": True}))
            except BaseException:
                for path in [root / "host.log", root / "owner.log"]:
                    if path.exists():
                        print(path.name, path.read_text(errors="replace")[-3500:])
                if host:
                    try:
                        last = view()
                        print({key: last["goal"][key] for key in ("phase", "rounds_used", "rounds_reserved")})
                        print(last["runtime"]["message"])
                        print("starts:", len(calls("thread-follower-start-turn")))
                    except Exception:
                        pass
                raise
            finally:
                if host:
                    host.close()
                if owner and owner.poll() is None:
                    owner.terminate()
                    owner.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    run(args.binary.resolve())
