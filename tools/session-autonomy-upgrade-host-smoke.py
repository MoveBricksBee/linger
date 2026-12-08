"""Retire ownerless running and paused records in a private profile before manual sends."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import time
from uuid import uuid4

from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader


def load(name):
    loader = SourceFileLoader(name, str(Path(__file__).with_name(name + ".py")))
    module = module_from_spec(spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def run(binary, output):
    helpers = load("chatgpt-dual-transport-live-check")
    faults = load("chatgpt-dual-transport-fault-smoke")
    sdk = load("session-autonomy-host-smoke")
    helpers.stripped_environment()
    os.environ["LINGER_TEST_NATIVE_EXECUTABLE"] = str(Path(shutil.which("node")).resolve())
    directory = output.resolve() / ("upgrade-" + uuid4().hex[:8])
    directory.mkdir(parents=True)
    os.environ["CODEX_HOME"] = str(directory / "codex-home")
    profile = directory / "profile"
    database = profile / "session_autonomy.db"
    host = helpers.Host(binary, profile, directory / "before-upgrade.log")

    def api(request, expected=200):
        status, result = helpers.api(host.origin, "/session-autonomy", request, host.control["token"])
        assert status == expected, (request, status, result)
        return result

    def quota(percent, account="fixture-account"):
        status, _ = helpers.api(host.origin, "/session-autonomy/quota-fixture", {
            "accountId":account,"userId":"fixture-user-a","refreshAtRead":True,
            "primary":{"usedPercent":percent,"resetsAt":int(time.time())+4},"rawLimits":{},
        }, host.control["token"])
        assert status == 200

    def rows():
        with sqlite3.connect(database) as connection:
            return {value["id"]:value for (record,) in connection.execute("SELECT body FROM goals") if (value := json.loads(record))}

    def setup(name, percent, prepare_native=True):
        project = directory / name
        project.mkdir()
        (project / "app-server").write_text(sdk.sdk(faults.FAKE_SDK), encoding="utf-8")
        (project / "case.json").write_text(json.dumps({"mode":"hold" if name == "running" else "finish"}), encoding="utf-8")
        quota(percent)
        session = host.call("create",cwd=str(project),transport="silent")["sessionId"]
        thread = host.call("prepare",sessionId=session)["threadId"] if prepare_native else None
        scope = api({"action":"status","sessionId":session})["accountScope"]
        goal = api({"action":"enroll","operationId":"before-"+name,"sessionId":session,"accountScope":scope,
                    "requirement":"Preserve this historical task and allow manual control after upgrade."})["registrationGoalId"]
        return session, thread, goal, project

    try:
        paused = setup("paused", 100)
        blank = setup("blank", 100, prepare_native=False)
        for name, (_, _, goal_id, _) in (("paused", paused), ("blank", blank)):
            api({"action":"control","operationId":"pause-before-upgrade-"+name,"goalId":goal_id,
                 "expectedRevision":rows()[goal_id]["control_revision"],"control":{"action":"pause"}})
            assert rows()[goal_id]["phase"] == "paused"
        running = setup("running", 0)
        helpers.wait_until(lambda: (goal := rows()[running[2]])["phase"] == "running" and goal["rounds_used"] == 1,
                           timeout=35,label="legacy writer accepted a real simulated turn")
        token = host.control["token"]
        host.close()
        # Recreate the previous persisted owner shape while the private host is stopped.
        with sqlite3.connect(database) as connection:
            for (goal_id, blob) in connection.execute("SELECT id,body FROM goals").fetchall():
                entry = json.loads(blob)
                entry.pop("user_id")
                connection.execute("UPDATE goals SET body=? WHERE id=?", (json.dumps(entry), goal_id))
        sessions_file = profile / "sessions.json"
        stored = json.loads(sessions_file.read_text(encoding="utf-8"))
        for row in stored["sessions"]:
            row.pop("chatgptAutonomyUserId", None)
        sessions_file.write_text(json.dumps(stored), encoding="utf-8")
        host = helpers.Host(binary, profile, directory / "after-upgrade.log",previous_token=token)
        quota(0)
        assert api({"action":"status"})["goals"] == []
        assert len(faults.logs(running[3], "turn/start")) == 1

        for name, (session, thread, goal, project) in (("paused", paused), ("blank", blank), ("running", running)):
            quota(0, "different-account")
            try:
                host.call("send",sessionId=session,text="wrong account",deliveryId="wrong-"+name)
            except RuntimeError as error:
                assert "原工作区账号" in str(error), error
            else:
                raise AssertionError("another workspace retired an unowned goal")
            quota(0)
            count = len(faults.logs(project,"turn/start"))
            try:
                host.call("send",sessionId=session,text="manual send after upgrade",deliveryId="manual-"+name)
            except RuntimeError as error:
                assert name == "running" and "收束" in str(error), error
                assert len(faults.logs(project,"turn/start")) == count
                helpers.wait_until(lambda:rows()[goal]["phase"] == "cancelled",timeout=40,label="legacy writer drains without relaunch")
                host.call("send",sessionId=session,text="manual send after upgrade",deliveryId="manual-"+name)
            helpers.wait_until(lambda:len(faults.logs(project,"turn/start")) == count+1,timeout=15,label="manual message accepted")
            assert rows()[goal]["phase"] == "cancelled" and "user_id" not in rows()[goal]
            live_thread = helpers.row_of(host.state(session),session)["chatgptThreadId"]
            if thread:
                assert live_thread == thread
            else:
                assert live_thread and count == 0
                assert len([row for row in faults.logs(project, "request") if row["method"] == "thread/start"]) == 1
            with sqlite3.connect(database) as connection:
                assert not connection.execute("SELECT 1 FROM claims WHERE owner=?", (goal,)).fetchone()
        print(json.dumps({"ok":True,"legacyRunningAndPausedHandoff":True,"legacyBlankHandoff":True,"realModelCalls":0,
                          "binarySha256":hashlib.sha256(binary.read_bytes()).hexdigest(),"output":str(directory)}))
    finally:
        host.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    run(args.binary.resolve(), args.output)
