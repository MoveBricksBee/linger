"""Replay a Cursor-only, message-only goal against the isolated Linger host."""
import argparse
import hashlib
from concurrent.futures import Future
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
import os
from pathlib import Path
import socket
from threading import Event, Thread
from urllib.request import urlopen
from uuid import uuid4


def run(binary, output):
    loader = SourceFileLoader("cursor_host_fixture", str(Path(__file__).with_name("chatgpt-dual-transport-live-check.py")))
    helpers = module_from_spec(spec_from_loader(loader.name, loader))
    loader.exec_module(helpers)
    helpers.stripped_environment()
    os.environ["LINGER_TEST_CURSOR_BRIDGE"] = "1"
    directory = output.resolve() / ("cursor-" + uuid4().hex[:8])
    workspace, profile = directory / "project", directory / "profile"
    workspace.mkdir(parents=True)
    profile.mkdir()
    session = str(uuid4())
    fixture_token = uuid4().hex
    (profile / "control.json").write_text(json.dumps({"token":fixture_token}), encoding="utf-8")
    (profile / "sessions.json").write_text(json.dumps({"activeSessionId":session, "sessions":[{
        "id":session, "title":"Private Cursor fixture", "workspace":str(workspace), "workspace_source":"authoritative",
        "platform":"cursor", "messages":[],
    }]}), encoding="utf-8")
    host = helpers.Host(binary, profile, directory / "host.log", previous_token=fixture_token)
    bridge_thread = None
    running, ready, closing = Event(), Event(), Event()
    submitted = Future()

    def api(request):
        status, body = host.mobile("/api/session-autonomy", request)
        assert status == 200, (request, status, body)
        return body

    def current():
        return api({"action":"status", "sessionId":session})["goals"][-1]

    def control(goal, action):
        return api({"action":"control", "operationId":uuid4().hex, "goalId":goal["id"],
                    "expectedRevision":goal["control_revision"], "control":action})

    def sign_out_chatgpt():
        code, _ = helpers.api(host.origin, "/session-autonomy/quota-fixture", {"error":"ChatGPT 未登录"}, host.control["token"])
        assert code == 200

    try:
        sign_out_chatgpt()
        def respond_to_ide_commands():
            try:
                with urlopen(hook + "events?clientId=fixture", timeout=65) as stream:
                    ready.set()
                    for line in stream:
                        if not line.startswith(b"data: "):
                            continue
                        frame = json.loads(line[6:])
                        if "cmd" not in frame:
                            continue
                        kind = frame["cmd"]
                        ok = kind in {"composer.getStatus", "composer.submit"}
                        result = {"lingerIsComposerRunning":running.is_set()} if kind == "composer.getStatus" else {"ok":True, "kicked":True}
                        if kind == "composer.submit":
                            running.set()
                            submitted.set_result(frame["payload"])
                        status, _ = helpers.api(hook + "command-result", "", {"id":frame["id"], "ok":ok, "result":result})
                        assert status == 200
            except ConnectionResetError:
                if not closing.is_set():
                    raise

        preflight = api({"action":"preflight", "sessionId":session})
        assert preflight["mode"] == "manual_acceptance_required" and preflight["writerProof"] == "cursor_ide_agent"
        status = api({"action":"status", "sessionId":session})
        assert status["accountScope"] == "cursor-local" and status["executionClient"] == "cursor"
        request = {"action":"enroll", "sessionId":session, "accountScope":status["accountScope"],
                   "operationId":"cursor-first", "requirement":"Deliver the result in the original Cursor conversation."}
        goal_id = api(request)["registrationGoalId"]
        preparation = helpers.wait_until(lambda: view if (view := current())["runtime"]["manualPreparation"] else False,
                                         timeout=20, label="Cursor manual preparation")
        control(preparation["goal"], {"action":"pause"})
        assert current()["goal"]["phase"] == "paused"
        token = host.control["token"]
        host.close()
        host = helpers.Host(binary, profile, directory / "restarted.log", previous_token=token)
        sign_out_chatgpt()
        paused = current()["goal"]
        assert paused["id"] == goal_id and paused["phase"] == "paused" and paused["rounds_used"] == 0
        control(paused, {"action":"resume"})
        preparation = current()
        assert preparation["goal"]["phase"] == "needs_input" and preparation["goal"]["rounds_used"] == 0

        hook = f"http://127.0.0.1:{host.control['cursorPort']}/linger-bridge/"
        code, _ = helpers.api(hook + "heartbeat", "", {"clientId":"fixture", "workspacePaths":[str(workspace)]})
        assert code == 200
        bridge_thread = Thread(target=respond_to_ide_commands, daemon=True)
        bridge_thread.start()
        assert ready.wait(8), "Cursor command stream did not connect"

        port = int((profile / "bridge.port").read_text(encoding="utf-8"))
        with socket.create_connection(("127.0.0.1", port), timeout=25) as connection, connection.makefile("rb") as frames:
            def send(kind, payload):
                connection.sendall((json.dumps({"type":kind,"payload":payload}) + "\n").encode("utf-8"))

            send("bridgeHello", {"cwd":str(workspace), "cwdSource":"workspaceFolders", "replyReceipts":True,
                                 "autonomyProtocolVersion":1, "autonomyReportVersion":1})
            control(preparation["goal"], {"action":"confirm_preparation", "evidence":"Checked the project and the expected chat delivery."})
            dispatched = submitted.result(timeout=25)
            assert dispatched["composerId"] == session and goal_id in dispatched["text"]
            goal = current()["goal"]
            report = {"protocolVersion":1, "reportId":"cursor-message-only", "goalId":goal_id,
                      "requirementRevision":goal["requirement_revision"], "generation":goal["generation"],
                      "stepId":"delivery", "status":"proposed_complete", "summary":"Cursor delivered in chat.", "evidence":[]}
            send("waitRequest", {"sessionId":session, "composerId":session, "mcpClient":"cursor", "requestId":"cursor-finalize",
                                 "message":report["summary"], "executionReport":report})
            while (line := frames.readline()):
                frame = json.loads(line)
                assert frame["type"] != "waitCancel", frame["payload"].get("reason")
                if frame["type"] == "resolveChecked":
                    payload = frame["payload"]
                    assert payload["requestId"] == "cursor-finalize" and payload["controller"]["directive"] == "finalize"
                    send("resolveReceipt", {**payload, "accepted":True})
                    running.clear()
                    break
            else:
                raise AssertionError("Cursor did not receive the finalize decision")

            delivery = helpers.wait_until(lambda: view if (view := current())["goal"]["phase"] == "awaiting_acceptance" else False,
                                          timeout=35, label="Cursor chat-only delivery")
            message_id = delivery["result"]["messageId"]
            assert message_id and not delivery["result"]["links"], delivery["result"]
            assert message_id == delivery["runtime"]["resultMessageId"]
            messages = host.state(session)["activeSession"]["messages"]
            assert any(item["id"] == message_id and item["role"] == "assistant" and report["summary"] in item["body"] for item in messages)
            control(delivery["goal"], {"action":"accept", "artifact_hash":delivery["result"]["artifactHash"]})
            assert current()["goal"]["phase"] == "completed"
            next_goal = api({**request, "operationId":"cursor-next", "previousGoalId":goal_id,
                             "requirement":"Queue a new goal after the chat-only delivery."})["registrationGoalId"]
            assert next_goal != goal_id and current()["result"] is None
        print(json.dumps({"ok":True,"privateHost":True,"realModelCalls":0,"cursorSignedOutRegistration":True,
                          "preparationPauseRestartResume":True,"chatOnlyDeliveryMessage":True,"nextCursorGoal":True,
                          "binarySha256":hashlib.sha256(binary.read_bytes()).hexdigest(),"output":str(directory)}))
    finally:
        closing.set()
        host.close()
        if bridge_thread:
            bridge_thread.join(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    run(args.binary.resolve(), args.output)
