"""Private Linger host and SDK replay for draft enrollment, restart and account scope."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time
import uuid

from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader


def load(name, filename):
    loader = SourceFileLoader(name, str(Path(__file__).with_name(filename)))
    spec = spec_from_loader(name, loader)
    module = module_from_spec(spec)
    loader.exec_module(module)
    return module


def run(binary, output):
    sdk = load("progress_sdk", "session-autonomy-host-smoke.py")
    helpers = load("progress_helpers", "chatgpt-dual-transport-live-check.py")
    faults = load("progress_faults", "chatgpt-dual-transport-fault-smoke.py")
    helpers.stripped_environment()
    node = Path(shutil.which("node")).resolve()
    os.environ["LINGER_TEST_NATIVE_EXECUTABLE"] = str(node)
    directory = output.resolve() / ("progress-" + uuid.uuid4().hex[:8])
    project = directory / "project"
    project.mkdir(parents=True)
    os.environ["CODEX_HOME"] = str(directory / "codex-home")
    engine = sdk.sdk(faults.FAKE_SDK)
    (project / "app-server").write_text(engine, encoding="utf-8")
    (project / "case.json").write_text('{"mode":"goal-only"}', encoding="utf-8")
    (project / "value.txt").write_text("bad", encoding="utf-8")
    (project / ".gitignore").write_text("sdk.jsonl\nstate-*.json\n", encoding="utf-8")
    subprocess.run(["git", "init", "--quiet", str(project)], check=True,
                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    (project / "verify.cjs").write_text("process.exit(require('fs').readFileSync('value.txt','utf8')==='good'?0:3);", encoding="utf-8")
    profile = directory / "profile"
    host = helpers.Host(binary, profile, directory / "first.log")

    def call(body, source="desktop", expected=200):
        if source == "desktop":
            status, response = helpers.api(host.origin, "/session-autonomy", body, host.control["token"])
        else:
            status, response = host.mobile("/api/session-autonomy?client=" + source, body)
        assert status == expected, (source, body["action"], status, response)
        return response

    def artifact_bytes(link):
        artifact_id = link.split("/")[2]
        status, result = host.mobile(f"/api/artifacts/{artifact_id}")
        assert status == 200, (artifact_id, status, result)
        return base64.b64decode(result["data"], validate=True)

    def quota(percent=100, account="fixture-account", error=None, user="fixture-user-a", live_user=None):
        live_identity = {} if live_user is None else {"currentIdentity":{"accountId":account,"userId":live_user}}
        status, _ = helpers.api(host.origin, "/session-autonomy/quota-fixture", {
            "accountId":account, "userId":user if account else None, "refreshAtRead":True, "error":error,
            "primary":{"usedPercent":percent,"resetsAt":int(time.time()) + 4},
            "secondary":{"usedPercent":0,"resetsAt":0},"rawLimits":{}, "limitReason":None, **live_identity,
        }, host.control["token"])
        assert status == 200

    def status(source="desktop"):
        return call({"action":"status","sessionId":session}, source)

    def current(source="desktop"):
        rows = status(source)["goals"]
        return rows[-1] if rows else None

    def phase(wanted):
        state = current()
        if state and state["goal"]["phase"] == "needs_input":
            raise AssertionError(state["runtime"]["message"])
        return state if state and state["goal"]["phase"] == wanted else False

    def control(operation, goal, action, source="desktop", expected=200):
        return call({"action":"control","operationId":operation,"goalId":goal["id"],
                     "expectedRevision":goal["control_revision"],"control":action}, source, expected)

    try:
        quota()
        session = host.call("create", cwd=str(project), transport="silent")["sessionId"]
        assert not helpers.row_of(host.state(session), session).get("chatgptThreadId")
        preflight = call({"action":"preflight","sessionId":session})
        assert preflight["reason"] == "native_thread_pending", preflight
        scope_a = status()["accountScope"]
        assert scope_a
        enrollment = {
            "action":"enroll", "operationId":"register-desktop", "sessionId":session,
            "accountScope":scope_a, "requirement":"让 value.txt 的内容恰好为 good，并验收交付。",
        }
        fresh_draft = host.call("create", cwd=str(project), transport="silent")["sessionId"]
        quota(0, live_user="fixture-user-b")
        assert status()["accountScope"] != scope_a
        rejected = call({**enrollment, "operationId":"stale-user-draft", "sessionId":fresh_draft}, "phone", 409)
        assert rejected == {"code":"autonomy_registration_scope_changed", "error":"autonomy_registration_scope_changed"}
        assert call({"action":"status", "sessionId":fresh_draft})["goals"] == []
        assert not faults.logs(project, "turn/start")
        quota()
        invalid = call({**enrollment, "operationId":"invalid-input", "inputs":["relative.txt"]}, "phone", 409)
        assert invalid == {"code":"autonomy_registration_rejected", "error":"输入文件必须使用绝对路径"}
        goal_id = call(enrollment)["registrationGoalId"]
        waiting = helpers.wait_until(lambda:phase("waiting_quota"), timeout=20, label="blank session waits for quota")
        assert waiting["goal"]["id"] == goal_id
        assert waiting["goal"]["rounds_used"] == 0
        assert waiting["checks"] == waiting["outputs"] == [] and waiting["preparingAcceptance"] is True
        assert not faults.logs(project,"turn/start")
        assert not helpers.row_of(host.state(session),session).get("chatgptThreadId")
        assert not (host.state(session).get("activeSession") or {}).get("messages", [])

        token = host.control["token"]
        host.close()
        host = None
        host = helpers.Host(binary, profile, directory / "restarted.log", previous_token=token)
        quota()
        lookup = {"action":"registration", "operationId":enrollment["operationId"], "sessionId":session}
        assert call({**lookup, "accountScope":scope_a}, "phone")["registrationGoalId"] == goal_id
        assert current("web")["goal"]["id"] == goal_id
        quota(error="fixture quota service temporarily unavailable")
        helpers.wait_until(lambda:current("phone")["runtime"]["quotaStatus"]=="unavailable",
                           timeout=20,label="temporary quota outage keeps the visible goal")
        quota(account=None,error="ChatGPT 未登录")
        assert not status("phone")["goals"] and status("phone")["requiresLogin"]
        quota(0,account="different-account")
        assert not status("web")["goals"] and not status("web")["requiresLogin"]
        quota(0, live_user="fixture-user-b")
        assert not any(status(source)["goals"] for source in ("desktop", "phone", "web"))
        assert call(lookup, "web")["registrationGoalId"] is None
        assert call({"action":"inbox"}, "phone")["total"] == 0
        assert call({"action":"activity","goalId":goal_id}, "web", 409)["error"] == "autonomy_goal_account_changed"
        for action in ({"action":"pause"}, {"action":"amend","requirement":"不属于当前用户"}, {"action":"stop"}):
            error = control("B-" + action["action"], waiting["goal"], action, "phone", 409)
            assert error["error"] == "autonomy_goal_account_changed"
        time.sleep(5)
        assert not faults.logs(project, "turn/start")
        quota()
        control("phone-pause", current()["goal"], {"action":"pause"}, "phone")
        paused = current()["goal"]
        assert paused["phase"] == "paused"
        duplicate = call({**enrollment,"operationId":"late-web"}, "web")
        assert duplicate["goals"][-1]["goal"] == paused
        conflict = call({**enrollment,"operationId":"different-web","requirement":"别的目标"}, "web", 409)
        assert conflict["error"] == "autonomy_session_has_goal"
        for name, value in {"outputs":["value.txt"], "resources":["database"], "inputs":[str(project / "verify.cjs")],
                            "checks":[{"name":"value", "argv":[str(node),"verify.cjs"], "protectedInputs":["verify.cjs"]}],
                            "previousGoalId":"wrong-goal"}.items():
            conflict = call({**enrollment, "operationId":"different-" + name, name:value}, "web", 409)
            assert conflict["error"] == "autonomy_session_has_goal", conflict
        control("desktop-amend", paused, {"action":"amend","requirement":paused["requirement"] + "\n\n补充要求：检查真实结果。"})
        control("stale-web-amend", paused, {"action":"amend","requirement":"陈旧目标"}, "web", 409)
        quota(0)
        time.sleep(2)
        last = current("web")["goal"]
        assert last["phase"] == "paused" and last["requirement_revision"] == 2
        assert last["max_rounds"] == paused["max_rounds"] and last["rounds_used"] == 0
        assert not faults.logs(project, "turn/start")
        control("user-resume", last, {"action":"resume"}, "phone")
        complete = helpers.wait_until(lambda:phase("completed"), timeout=110, label="generated baseline and verification after restart")
        assert complete["goal"]["id"] == goal_id
        thread = helpers.row_of(host.state(session), session)["chatgptThreadId"]
        assert complete["goal"]["thread_id"] == thread
        assert complete["goal"]["rounds_used"] == 2
        assert complete["goal"]["rounds_reserved"] == 0
        assert (project / "value.txt").read_text() == "good"
        assert len(faults.logs(project, "turn/start")) == 2
        starts = [entry for entry in faults.logs(project, "request") if entry["method"] == "thread/start"]
        assert len(starts) == 1, starts
        assert complete["result"]["links"], complete["result"]
        assert complete["result"]["messageId"] == complete["runtime"]["resultMessageId"]
        assert complete["checks"][0]["nodeGuard"]["testFile"] == "generated-check.cjs"
        activity = call({"action":"activity", "goalId":goal_id})
        baseline = json.loads(activity["acceptance"]["baselineLogs"][0])
        assert baseline["nativeResult"]["assertionFailures"] == 1 and baseline["nativeResult"]["executed"] == 2
        final_check = json.loads(complete["runtime"]["verificationLogs"][0])
        assert final_check["exitCode"] == 0 and final_check["nativeResult"]["executed"] == 2
        raw_messages = [entry["text"] for entry in faults.logs(project,"turn/start")]
        assert all(text.startswith("[Linger 主机托管初始化 protocol v1]") for text in raw_messages)
        assert "当前为验收准备阶段" in raw_messages[0] and "按冻结的 steps 报告" in raw_messages[1]
        mobile_messages = (host.state(session).get("activeSession") or {}).get("messages", [])
        assert any(message.get("autonomyControl") and message["body"].startswith("自动执行") for message in mobile_messages)

        before = sorted((profile / "session-autonomy-inputs").iterdir())
        quota(live_user="fixture-user-b")
        denied = call({"action":"save_schedule", "operationId":"B-schedule", "scheduleId":"B-on-A-session",
                       "expectedRevision":0,"sessionId":session,"title":"Scheduled task", "requirement":"Reuse the original session",
                       "enabled":True,"nextRunAtMs":int(time.time()*1000),"intervalMs":None,"eventEnabled":False}, "phone", 409)
        assert denied["error"] == "autonomy_goal_account_changed"
        refused = call({**enrollment,"operationId":"B-own-draft","accountScope":status("phone")["accountScope"]}, "phone", 409)
        assert refused == {"code":"autonomy_registration_rejected","error":"autonomy_goal_account_changed"}
        assert call({"action":"schedules"})["schedules"] == []
        assert sorted((profile / "session-autonomy-inputs").iterdir()) == before

        quota()
        second = call({**enrollment,"operationId":"second-goal","previousGoalId":goal_id,
                       "requirement":"明确创建的下一个目标"}, "desktop")["registrationGoalId"]
        assert second != goal_id
        assert call(enrollment, "web")["registrationGoalId"] == goal_id
        assert current("phone")["goal"]["id"] == second
        assert current("phone")["result"] is None
        control("stop-second", current()["goal"], {"action":"stop"}, "phone")

        # A separate cold-start path has no Pause, Resume, Amend, or manual turn.
        unattended = directory / "unattended"
        unattended.mkdir()
        for name in ("app-server", "case.json", ".gitignore"):
            (unattended / name).write_bytes((project / name).read_bytes())
        (unattended / "value.txt").write_text("bad", encoding="utf-8")
        subprocess.run(["git", "init", "--quiet", str(unattended)], check=True,
                       creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        session = host.call("create", cwd=str(unattended), transport="silent")["sessionId"]
        auto_request = {**enrollment,"operationId":"automatic-restart","sessionId":session}
        auto_goal = call(auto_request)["registrationGoalId"]
        waiting_auto = helpers.wait_until(lambda:phase("waiting_quota"), timeout=20, label="unattended draft at zero quota")
        assert waiting_auto["goal"]["rounds_used"] == 0 and waiting_auto["checks"] == waiting_auto["outputs"] == []
        assert not helpers.row_of(host.state(session), session).get("chatgptThreadId")
        assert not (host.state(session).get("activeSession") or {}).get("messages", [])
        token = host.control["token"]
        host.close()
        host = None
        host = helpers.Host(binary, profile, directory / "unattended-restart.log", previous_token=token)
        quota()
        assert current("phone")["goal"]["id"] == auto_goal
        assert current("web")["goal"]["phase"] == "waiting_quota"
        assert not faults.logs(unattended, "turn/start")
        quota(0)
        done = helpers.wait_until(lambda:phase("completed"), timeout=110, label="unattended quota recovery and verification")
        assert done["goal"]["id"] == auto_goal and done["goal"]["control_revision"] == waiting_auto["goal"]["control_revision"]
        assert done["goal"]["thread_id"] == helpers.row_of(host.state(session), session)["chatgptThreadId"]
        assert done["goal"]["rounds_used"] == 2 and len(faults.logs(unattended, "turn/start")) == 2
        assert len([row for row in faults.logs(unattended, "request") if row["method"] == "thread/start"]) == 1
        activity = call({"action":"activity","goalId":auto_goal})
        assert json.loads(activity["acceptance"]["baselineLogs"][0])["nativeResult"]["assertionFailures"] == 1
        assert json.loads(done["runtime"]["verificationLogs"][0])["exitCode"] == 0
        assert not any(row["kind"] == "control" for row in activity["events"])

        enrollment = {**enrollment, "outputs":["value.txt"],
                      "checks":[{"name":"value check", "argv":[str(node),"verify.cjs"], "protectedInputs":["verify.cjs"]}]}

        manual = directory / "manual"
        manual.mkdir()
        (manual / "app-server").write_text(engine.replace(
            'config.mode==="hold"&&state.turns.length===1', 'text==="manual takeover while quota is exhausted"'), encoding="utf-8")
        (manual / "case.json").write_text('{"mode":"autonomy"}', encoding="utf-8")
        (manual / "verify.cjs").write_bytes((project / "verify.cjs").read_bytes())
        session = host.call("create", cwd=str(manual), transport="silent")["sessionId"]
        quota()
        managed = call({**enrollment,"sessionId":session,"operationId":"manual-draft"})["registrationGoalId"]
        helpers.wait_until(lambda:phase("waiting_quota"), timeout=20, label="second blank session waits")
        host.call("send",sessionId=session,text="manual takeover while quota is exhausted",deliveryId="manual-message")
        human_thread = helpers.row_of(host.state(session),session)["chatgptThreadId"]
        paused = current()["goal"]
        assert paused["id"] == managed and paused["phase"] == "paused"
        quota(0)
        failure = control("premature-resume", paused, {"action":"resume"}, "phone", 409)
        assert failure["error"] == "autonomy_manual_turn_active", failure
        (manual / "release.flag").touch()
        helpers.wait_until(lambda:faults.logs(manual,"terminal"), timeout=20, label="original manual turn ends")
        assert current()["goal"]["phase"] == "paused"
        assert len(faults.logs(manual,"turn/start")) == 1
        control("resume-after-human",paused,{"action":"resume"},"web")
        resumed = helpers.wait_until(lambda:phase("completed"), timeout=110, label="explicit resume reuses manual thread")
        assert resumed["goal"]["thread_id"] == human_thread and resumed["goal"]["id"] == managed
        assert resumed["goal"]["rounds_used"] == 3
        assert helpers.row_of(host.state(session),session)["chatgptThreadId"] == human_thread
        assert len(faults.logs(manual,"turn/start")) == 3

        restricted = directory / "restricted"
        restricted.mkdir()
        folder_sdk = engine.replace('sandbox:{type:"dangerFullAccess"}', 'sandbox:{type:"readOnly"}').replace(
            'if(status==="completed"){', 'if(false){', 1).replace(
            "event('item/agentMessage/delta',{turnId:turn.id,itemId:'activity-'+turn.id,delta:'new activity'});",
            "fs.mkdirSync(path.join(cwd,'dist/docs'),{recursive:true});"
            "fs.writeFileSync(path.join(cwd,'dist/result.txt'),repairing?'good':'bad');"
            "fs.writeFileSync(path.join(cwd,'dist/docs/readme.txt'),'delivery documentation');")
        (restricted / "app-server").write_text(folder_sdk, encoding="utf-8")
        (restricted / "case.json").write_text('{"mode":"autonomy"}', encoding="utf-8")
        (restricted / "verify.cjs").write_bytes((project / "verify.cjs").read_bytes())
        (restricted / ".gitignore").write_text("sdk.jsonl\nstate-*.json\n", encoding="utf-8")
        subprocess.run(["git","init","--quiet",str(restricted)],check=True,
                       creationflags=getattr(subprocess,"CREATE_NO_WINDOW",0))
        session = host.call("create", cwd=str(restricted), transport="silent")["sessionId"]
        approval_id = call({**enrollment,"sessionId":session,"operationId":"restricted-draft","outputs":["dist"]})["registrationGoalId"]
        required = helpers.wait_until(lambda:current() if current()["goal"]["phase"]=="needs_input" and current()["runtime"]["manualPreparation"] else False,
                                      timeout=25,label="manual preparation is required")
        assert required["goal"]["phase"] == "needs_input"
        assert not faults.logs(restricted,"turn/start")
        control("prep",required["goal"],{"action":"confirm_preparation","evidence":"通过原会话确认项目可读，并已记录人工验收方法。"})
        first = helpers.wait_until(lambda:phase("awaiting_acceptance"),timeout=65,label="first manual delivery")
        assert first["goal"]["id"] == approval_id
        files = dict(zip(first["result"]["paths"], first["result"]["links"], strict=True))
        assert set(files) == {"dist/docs/readme.txt", "dist/result.txt"}
        assert artifact_bytes(files["dist/result.txt"]) == b"bad"
        first_hash = first["result"]["artifactHash"]
        returned = {"action":"return_for_repair","artifact_hash":first_hash,"reason":"value.txt 仍不是 good"}
        control("return",first["goal"],returned,"phone")
        control("return",first["goal"],returned,"phone")
        control("late-accept",first["goal"],{"action":"accept","artifact_hash":first_hash},"web",409)
        next_result = helpers.wait_until(lambda:phase("awaiting_acceptance"),timeout=65,label="new manual delivery")
        assert (restricted / "value.txt").read_text() == "good"
        assert next_result["goal"]["rounds_used"] == first["goal"]["rounds_used"] + 1
        assert next_result["result"]["artifactHash"] != first_hash
        assert next_result["result"]["links"] != first["result"]["links"]
        control("accept-current",next_result["goal"],{"action":"accept","artifact_hash":next_result["result"]["artifactHash"]},"web")
        accepted = current("phone")
        assert accepted["goal"]["phase"] == "completed"

        # The transport may persist the typed report as a chat summary even
        # without a native answer. Replay after that private message is absent.
        token = host.control["token"]
        host.close()
        host = None
        sessions_file = profile / "sessions.json"
        sessions = json.loads(sessions_file.read_text(encoding="utf-8"))
        folder_session = next(row for row in sessions["sessions"] if row["id"] == session)
        folder_session["messages"] = [message for message in folder_session["messages"]
                                      if message["id"] != accepted["result"]["messageId"]]
        sessions_file.write_text(json.dumps(sessions), encoding="utf-8")
        host = helpers.Host(binary, profile, directory / "directory-restart.log", previous_token=token)
        quota(0)
        directory_result = current("phone")["result"]
        assert directory_result["messageId"] is None
        assert directory_result["links"] == accepted["result"]["links"]
        current_files = dict(zip(directory_result["paths"], directory_result["links"], strict=True))
        assert artifact_bytes(current_files["dist/result.txt"]) == b"good"
        assert artifact_bytes(files["dist/result.txt"]) == b"bad"

        no_report = directory / "no-report"
        no_report.mkdir()
        (no_report / "app-server").write_text(engine, encoding="utf-8")
        (no_report / "case.json").write_text('{"mode":"finish"}', encoding="utf-8")
        (no_report / "verify.cjs").write_bytes((project / "verify.cjs").read_bytes())
        session = host.call("create", cwd=str(no_report), transport="silent")["sessionId"]
        call({**enrollment,"sessionId":session,"operationId":"missing-report"})
        attention = helpers.wait_until(lambda:current() if current()["goal"]["phase"]=="needs_input" else False,
                                       timeout=65,label="only one missing-report nudge")
        attempts = faults.logs(no_report,"turn/start")
        assert len(attempts) == 2, attempts
        assert "请核对已完成的工作并补交 executionReport" in attempts[1]["text"]
        assert "[Linger 主机托管初始化 protocol v1]" not in attempts[1]["text"]
        assert attention["runtime"]["missingReportPrompts"] == 1
        status("phone"); status("web"); status("desktop")
        assert len(faults.logs(no_report,"turn/start")) == 2

        uncertain = directory / "uncertain-thread"
        uncertain.mkdir()
        (uncertain / "app-server").write_text(engine.replace(
            "reply(r,{...threadResult(),...ownerOptions});break;",
            'if(r.method==="thread/start"){log({event:"thread-start-ack-lost"});process.exit(17);}\n'
            " reply(r,{...threadResult(),...ownerOptions});break;"), encoding="utf-8")
        (uncertain / "case.json").write_text('{"mode":"autonomy"}', encoding="utf-8")
        (uncertain / "verify.cjs").write_bytes((project / "verify.cjs").read_bytes())
        session = host.call("create",cwd=str(uncertain),transport="silent")["sessionId"]
        call({**enrollment,"sessionId":session,"operationId":"lost-native-thread-ack"})
        pending = helpers.wait_until(lambda:current() if current()["goal"]["phase"]=="needs_input" else False,
                                     timeout=60,label="unconfirmed native thread is parked")
        assert pending["runtime"]["threadStartRequested"]
        assert len(faults.logs(uncertain,"thread-start-ack-lost")) == 1
        control("recheck-native-binding",pending["goal"],{"action":"resume"},"web")
        helpers.wait_until(lambda:current()["goal"]["phase"]=="needs_input",
                           timeout=20,label="binding is reconciled without another start")
        assert len(faults.logs(uncertain,"thread-start-ack-lost")) == 1
        assert not faults.logs(uncertain,"turn/start")

        refused = directory / "refused-thread"
        refused.mkdir()
        (refused / "app-server").write_text(engine.replace(
            "reply(r,{...threadResult(),...ownerOptions});break;",
            'if(r.method==="thread/start"&&!fs.existsSync("allow-thread.flag")){'
            'log({event:"thread-start-rejected"});emit({id:r.id,error:{code:-32000,message:"fixture refused thread start"}});break;}\n'
            " reply(r,{...threadResult(),...ownerOptions});break;"), encoding="utf-8")
        (refused / "case.json").write_text('{"mode":"autonomy"}', encoding="utf-8")
        (refused / "verify.cjs").write_bytes((project / "verify.cjs").read_bytes())
        session = host.call("create", cwd=str(refused), transport="silent")["sessionId"]
        refused_id = call({**enrollment, "sessionId":session, "operationId":"definite-native-rejection"})["registrationGoalId"]
        rejected = helpers.wait_until(lambda:current() if current()["goal"]["phase"] == "needs_input" else False,
                                      timeout=35,label="definitive SDK refusal is recoverable")
        assert "fixture refused thread start" in rejected["runtime"]["message"]
        assert not rejected["runtime"]["threadStartRequested"] and not faults.logs(refused, "turn/start")
        (refused / "allow-thread.flag").touch()
        control("resume-after-refusal", rejected["goal"], {"action":"resume"})
        resumed = helpers.wait_until(lambda:phase("completed"), timeout=85, label="explicit resume after rejected SDK call")
        assert resumed["goal"]["id"] == refused_id
        assert len([entry for entry in faults.logs(refused, "request") if entry["method"] == "thread/start"]) == 2
        assert len(faults.logs(refused, "thread-start-rejected")) == 1
        result = {"ok":True,"privateHost":True,"sources":3,"sameWorkspaceAccountSwitchWithStaleQuota":True,
                  "foreignScheduleRejected":True,"directoryOnlyDelivery":True,
                  "unattendedRestartAndGeneratedAcceptance":True,"definiteBindingRejectionRecovered":True,
                  "manualAcceptance":True,"missingReportNudges":1,"uncertainBindingStarts":1,
                  "realModelCalls":0,"binarySha256":hashlib.sha256(binary.read_bytes()).hexdigest(),"output":str(directory)}
        (directory / "result.json").write_text(json.dumps(result,indent=2),encoding="utf-8")
        print(json.dumps(result))
    finally:
        if host:
            host.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=Path(".linger-recon/session-automation-progress-host"))
    args = parser.parse_args()
    run(args.binary.resolve(), args.output)
