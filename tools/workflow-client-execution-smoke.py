"""Run Git-backed workflow steps against isolated native and ACP protocol fixtures."""
import argparse
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import sqlite3
import subprocess
import uuid


TOOLS = Path(__file__).resolve().parent
HELPERS = runpy.run_path(str(TOOLS / "chatgpt-dual-transport-live-check.py"))
SDK = runpy.run_path(str(TOOLS / "chatgpt-dual-transport-fault-smoke.py"))["FAKE_SDK"]
ACP = r'''
const fs=require("node:fs"), path=require("node:path"), crypto=require("node:crypto");
const sessions=new Map();
const reply=value=>process.stdout.write(JSON.stringify({jsonrpc:"2.0",...value})+"\n");
require("node:readline").createInterface({input:process.stdin}).on("line",line=>{
  const {id,method,params:p={}}=JSON.parse(line);
  let result={};
  if(method==="initialize")result={protocolVersion:1,agentCapabilities:{}};
  else if(method==="session/new"){
    const sessionId=crypto.randomUUID();
    sessions.set(sessionId,{cwd:p.cwd,mode:null,model:null});
    result={sessionId,modes:{currentModeId:"default",availableModes:[{id:"default",name:"Default"},{id:"plan",name:"Plan"}]},models:{currentModelId:"fixture",availableModels:[{modelId:"fixture",name:"Fixture"}]}};
  }else if(method==="session/set_mode")sessions.get(p.sessionId).mode=p.modeId;
  else if(method==="session/set_model")sessions.get(p.sessionId).model=p.modelId;
  else if(method==="session/prompt"){
    const {cwd,mode,model}=sessions.get(p.sessionId),prompt=p.prompt.map(x=>x.text||"").join("");
    const name=/^Linger workflow step: (.+)$/m.exec(prompt)[1],dispatchId=/^Dispatch: (.+)$/m.exec(prompt)[1];
    let summary,review=null;
    if(name==="Plan")summary="PLAN_READY";
    else if(name==="Seed evidence"){
      fs.writeFileSync(path.join(cwd,"file.txt"),"after");summary="CHANGE_READY";
    }
    else if(name==="Kiro implementation"){
      if(!prompt.includes("NATIVE_READY")||!fs.existsSync(path.join(cwd,"native-result.txt"))||model!=="fixture")throw Error("Missing native handoff or selected Kiro model");
      fs.writeFileSync(path.join(cwd,"kiro-result.txt"),"kiro\n");summary="KIRO_READY";
    }else if(name==="Review"){
      if(mode!=="plan"||!prompt.includes("KIRO_READY")||!fs.existsSync(path.join(cwd,"kiro-result.txt")))throw Error("Missing read-only review mode or checkpoint");
      summary="REVIEW_PASSED";review={verdict:"passed",findings:[]};
    }else if(name==="Evidence review"){
      const input=JSON.parse(prompt.split("Input data (quoted JSON):\n")[1].split("\n\nThis is an automated")[0]);
      if(mode==="plan"||input.runWorkspace!==null||!input.codeDiff.includes("kiro-result.txt")||input.verificationEvidence.status!=="passed"||!input.codeSnapshotId)throw Error("Incorrect Kiro evidence review handoff");
      if(fs.existsSync(path.join(cwd,"kiro-result.txt")))throw Error("Evidence reviewer bound to project files");
      summary="EVIDENCE_PASSED";review={verdict:"passed",findings:[]};
    }else throw Error("Unexpected fixture step");
    fs.appendFileSync(process.env.LINGER_WORKFLOW_FIXTURE_LOG,JSON.stringify({name,cwd,mode,model})+"\n");
    const text=summary+"\n\x60\x60\x60linger-workflow-result\n"+JSON.stringify({version:1,status:"completed",dispatchId,summary,review})+"\n\x60\x60\x60";
    reply({method:"session/update",params:{sessionId:p.sessionId,sessionUpdate:"agent_message_chunk",content:{type:"text",text}}});
    result={stopReason:"end_turn"};
  }
  if(id!=null)reply({id,result});
});
'''
NATIVE_RESULT = r'''if(!turn.text.includes("PLAN_READY"))throw Error("Missing plan");
    fs.writeFileSync(path.join(cwd,"native-result.txt"),"native\n");
    const dispatchId=/^Dispatch: (.+)$/m.exec(turn.text)[1];
    const text="NATIVE_READY\n\x60\x60\x60linger-workflow-result\n"+JSON.stringify({version:1,dispatchId,status:"completed",summary:"NATIVE_READY",review:null})+"\n\x60\x60\x60";'''


def install_review_sdk(directory):
    # The private host uses Node as its app-server executable. Place the fixture
    # at Node's script path inside the new review session's working directory.
    reviewer = SDK.replace('sandbox:{type:"dangerFullAccess"}', 'sandbox:{type:"readOnly",networkAccess:false}')
    reviewer = reviewer.replace('case "project/list":', '''
      case "config/read":reply(r,{config:{mcp_servers:{linger:{command:"node",args:["/tmp/linger.js"],tool_timeout_sec:null,enabled:true},remote:{url:"https://example.invalid/mcp",required:true,tool_timeout_sec:null,enabled:true}}}});break;
      case "project/list":''')
    reviewer = reviewer.replace('case "thread/resume":reply(r,threadResult());',
        'case "thread/resume":if(process.argv.some(x=>x.startsWith("mcp_servers.linger."))||p.permissions!==":read-only"||p.approvalPolicy!=="never"||p.config.mcp_servers.linger.enabled!==false||p.config.mcp_servers.linger.command!=="node"||p.config.mcp_servers.remote.enabled!==false||p.config.mcp_servers.remote.url!=="https://example.invalid/mcp"||p.config.mcp_servers.remote.required!==false)throw Error("Expected read-only review");reply(r,threadResult());')
    reviewer = reviewer.replace('else reply(r,{data:[{name:"linger",tools:{wait_for_user_input:{name:"wait_for_user_input"}}}],nextCursor:null});',
        'else reply(r,{data:[{name:"linger",runtimeStatus:"disabled"}],nextCursor:null});')
    reviewer = reviewer.replace('case "turn/start":{', 'case "turn/start":{if(p.permissions!==":read-only")throw Error("Review turn requires read-only permissions");')
    reviewer = reviewer.replace('const text="fixture-answer:"+turn.text;', r'''
    const input=JSON.parse(turn.text.split("Input data (quoted JSON):\n")[1].split("\n\nThis is an automated")[0]);
    if(input.runWorkspace!==null||!input.codeDiff.includes("kiro-result.txt")||input.verificationEvidence.status!=="passed")throw Error("Missing review evidence");
    const dispatchId=/^Dispatch: (.+)$/m.exec(turn.text)[1];
    const text="NATIVE_REVIEW\n\x60\x60\x60linger-workflow-result\n"+JSON.stringify({version:1,dispatchId,status:"completed",summary:"NATIVE_REVIEW",review:{verdict:"passed",findings:[]}})+"\n\x60\x60\x60";''')
    (directory / "app-server").write_text(reviewer, encoding="utf-8")
    (directory / "case.json").write_text('{"mode":"normal"}', encoding="utf-8")


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True,
                   creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))


def step(name, role, engine, previous=None, **target):
    return {"id": name.split()[0].lower(), "name": name, "role": role,
            "target": {"engine": engine, **target}, "instruction": name,
            "inputs": [previous] if previous else [], "confirmAfter": False}


def check(binary, base, mismatch):
    cwd = base / "project"
    cwd.mkdir(parents=True)
    (cwd / ".gitignore").write_text("sdk.jsonl\nstate-*.json\n", encoding="utf-8")
    native = SDK.replace('const text="fixture-answer:"+turn.text;', NATIVE_RESULT)
    if mismatch:
        native = native.replace('case "thread/read":reply(r,threadResult());break;',
            'case "thread/read":{const v=threadResult();v.thread.cwd=process.env.USERPROFILE;reply(r,v);break;}')
    (cwd / "app-server").write_text(native, encoding="utf-8")
    (cwd / "case.json").write_text('{"mode":"normal"}', encoding="utf-8")
    git(cwd, "init", "--quiet")
    git(cwd, "add", ".")
    git(cwd, "-c", "user.name=Fixture", "-c", "user.email=fixture@localhost", "commit", "-qm", "fixture")

    host = HELPERS["Host"](binary, base / "profile", base / "host.log")
    def workflow(action, **payload):
        code, value = HELPERS["api"](host.origin, "/workflows", {"action": action, **payload}, host.control["token"])
        assert code == 200, (code, value)
        return value
    try:
        steps = [step("Plan", "plan", "kiro"), step("Native implementation", "execute", "chatgpt", "plan", transport="silent")]
        if not mismatch:
            steps.extend([step("Kiro implementation", "execute", "kiro", "native", model="fixture"),
                          step("Review", "review", "claude", "kiro"),
                          step("Evidence review", "review", "kiro", "review")])
            steps[-1]["confirmAfter"] = True
            steps.append(step("Silent review", "review", "chatgpt", "evidence", transport="silent"))
        check_file = "native-result.txt" if mismatch else "kiro-result.txt"
        definition = {"schemaVersion": 1, "id": "client-execution-fixture", "name": "Client execution fixture", "revision": 0,
                      "workspace": str(cwd), "steps": steps, "runtimeFiles": [],
                      "verificationCommands": [["git", "status", "--short", "--", check_file]],
                      "limits": {"maxReworks": 0, "stepTimeoutMs": 45000, "runTimeoutMs": 120000}}
        run = workflow("start", definition=definition, requirement="Verify exact project and handoff.")
        def terminal():
            current = workflow("get", runId=run["id"])["run"]
            return current if current["status"] not in ("running", "queued") else None
        final = HELPERS["wait_until"](terminal, timeout=105, label="workflow completion")
        if not mismatch and final["status"] == "paused":
            assert final["currentStep"] == len(steps) - 1
            install_review_sdk(Path(final["reviewWorkspace"]).parent / "evidence" / ("step-" + steps[-1]["id"]))
            workflow("resume", runId=run["id"], revision=final["revision"])
            final = HELPERS["wait_until"](terminal, timeout=55, label="silent evidence review")
        if mismatch:
            assert final["status"] != "succeeded" and "chatgpt_execution_project_unconfirmed" in json.dumps(final)
            assert not (cwd / "native-result.txt").exists()
            assert '"event":"turn/start"' not in (cwd / "sdk.jsonl").read_text(encoding="utf-8")
        else:
            assert final["status"] == "succeeded", (final["status"], final.get("reason"))
            assert [a["stepId"] for a in final["artifacts"]] == ["plan", "native", "kiro", "review", "evidence", "silent"]
            assert final["artifacts"][-1]["codeSnapshotId"] == final["artifacts"][-2]["codeSnapshotId"]
            assert (cwd / "kiro-result.txt").read_text().strip() == "kiro"
            assert final["verification"]["status"] == "passed"
            records = [json.loads(s) for s in Path(os.environ["LINGER_WORKFLOW_FIXTURE_LOG"]).read_text().splitlines()]
            review = next(r for r in records if r["name"] == "Review")
            assert Path(review["cwd"]).resolve() != cwd.resolve() and review["mode"] == "plan"
    finally:
        host.close()


def check_antigravity(binary, base, mismatch, evidence_review=False):
    cwd = base / "project"
    cwd.mkdir(parents=True)
    (cwd / "file.txt").write_text("before", encoding="utf-8")
    git(cwd, "init", "--quiet")
    git(cwd, "add", ".")
    git(cwd, "-c", "user.name=Fixture", "-c", "user.email=fixture@localhost", "commit", "-qm", "fixture")
    conv = str(uuid.uuid4())
    config = {"source": str(uuid.uuid4()), "target": str(uuid.uuid4()), "created": conv,
              "workspace": str(cwd), "workflow": True, "revision": conv}
    (base / "mock.json").write_text(json.dumps(config), encoding="utf-8")
    ws = Path(os.environ["TEMP"]) / "linger-mobile-probe/node_modules/ws"
    assert ws.is_dir(), "Private CDP fixture needs the existing mobile-probe ws dependency"
    host = None
    with (base / "cdp.log").open("wb") as log:
        cdp = subprocess.Popen([shutil.which("node"), str(TOOLS / "fixtures/antigravity-cross-session-cdp.cjs"),
            str(ws), str(base), str(TOOLS.parent / "src-tauri/src/platforms/antigravity_desktop_ui.js")],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        try:
            ready = base / "cdp-ready.json"
            HELPERS["wait_until"](ready.is_file, timeout=10)
            os.environ["LINGER_ANTIGRAVITY_CDP_PORT"] = str(json.loads(ready.read_text())["port"])
            profile = base / "user"
            native = profile / ".gemini/antigravity"
            native.mkdir(parents=True)
            os.environ["USERPROFILE"] = str(profile)
            host = HELPERS["Host"](binary, base / "profile", base / "host.log")
            def api(action, **payload):
                code, value = HELPERS["api"](host.origin, "/workflows", {"action": action, **payload}, host.control["token"])
                assert code == 200, (code, value)
                return value
            definition = {"id": "ag-fixture", "schemaVersion": 1, "revision": 0, "name": "Antigravity project",
                "workspace": str(cwd), "steps": [step("Implement", "execute", "antigravity")],
                "limits": {"maxReworks": 0, "stepTimeoutMs": 45000, "runTimeoutMs": 90000},
                "verificationCommands": [["git", "diff", "--check"]]}
            if evidence_review:
                definition["steps"] = [step("Seed evidence", "execute", "kiro"),
                                       step("Review changes", "review", "antigravity", "seed")]
            run = api("start", definition=definition, requirement="Check the native project.")
            def dispatched():
                path = base / "cdp.jsonl"
                if path.exists():
                    return next((row["text"] for row in map(json.loads, path.read_text(encoding="utf-8").splitlines())
                                 if row.get("kind") == "send"), None)
            prompt = HELPERS["wait_until"](dispatched, timeout=20, label="private Antigravity accepted send")
            dispatch = re.search(r"^Dispatch: (.+)$", prompt, re.MULTILINE)[1]
            # The private client now binds its new native conversation and reports completion.
            result = {"version": 1, "dispatchId": dispatch, "status": "completed", "summary": "updated", "review": None}
            if evidence_review:
                data = json.loads(prompt.split("Input data (quoted JSON):\n")[1].split("\n\nThis is an automated")[0])
                assert data["runWorkspace"] is None and data["codeSnapshotId"]
                assert "+after" in data["codeDiff"] and data["verificationEvidence"]["status"] == "passed"
                result["review"] = {"verdict": "passed", "findings": []}
            rows = [{"type": "USER_INPUT", "content": prompt},
                    {"type": "PLANNER_RESPONSE", "status": "DONE", "content": "updated\n\x60\x60\x60linger-workflow-result\n" + json.dumps(result) + "\n\x60\x60\x60"}]
            transcript = native / "brain" / conv / ".system_generated/logs/transcript.jsonl"
            transcript.parent.mkdir(parents=True)
            transcript.write_text("\n".join(map(json.dumps, rows)), encoding="utf-8")
            with sqlite3.connect(native / "conversation_summaries.db") as db:
                db.execute("CREATE TABLE conversation_summaries(conversation_id, title, workspace_uris, status, last_modified_time, not_fully_idle, project_id)")
                db.execute("INSERT INTO conversation_summaries VALUES(?,?,?,?,?,?,?)", (conv, "fixture",
                    json.dumps([(profile if mismatch else cwd).as_uri()]), "CASCADE_RUN_STATUS_IDLE", "1", 0, "project"))
            if not mismatch and not evidence_review:
                (cwd / "file.txt").write_text("after", encoding="utf-8")
            def terminal():
                current = api("get", runId=run["id"])["run"]
                return current if current["status"] != "running" else None
            final = HELPERS["wait_until"](terminal, timeout=28, label="project-verified native checkpoint")
            if mismatch:
                assert final["status"] != "succeeded" and "antigravity_execution_project_unconfirmed" in json.dumps(final)
            else:
                assert final["status"] == "succeeded" and "after" in final["codeDiff"], (final["status"], final.get("reason"))
                if evidence_review:
                    assert final["lastReview"] == final["artifacts"][-1]["id"]
        finally:
            if host:
                host.close()
            cdp.terminate()
            cdp.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=TOOLS.parent / "src-tauri/target/debug/linger.exe")
    parser.add_argument("--output", type=Path, default=TOOLS.parent / ".linger-recon/workflow-step-clients/execution")
    parser.add_argument("--antigravity-only", action="store_true")
    args = parser.parse_args()
    HELPERS["stripped_environment"]()
    base = args.output.resolve() / uuid.uuid4().hex[:12]
    base.mkdir(parents=True)
    print("Fixture evidence:", base, flush=True)
    profile = base / "user"
    profile.mkdir()
    agent = base / "agent.cjs"
    agent.write_text(ACP, encoding="utf-8")
    os.environ.update(USERPROFILE=str(profile), LINGER_TEST_NATIVE_EXECUTABLE=shutil.which("node"),
                      LINGER_KIRO_ACP_FAKE=str(agent), LINGER_CLAUDE_ACP_FAKE=str(agent),
                      LINGER_WORKFLOW_FIXTURE_LOG=str(base / "acp.jsonl"))
    if not args.antigravity_only:
        for mismatch in [False, True]:
            check(args.binary.resolve(), base / ("mismatch" if mismatch else "handoff"), mismatch)
        print("PASS: Kiro plan -> silent ChatGPT development -> Kiro development -> Claude snapshot review -> Kiro and read-only ChatGPT evidence reviews; wrong native directory prevented sending.")
    for mismatch in [False, True]:
        check_antigravity(args.binary.resolve(), base / ("ag-mismatch" if mismatch else "ag-checkout"), mismatch)
    check_antigravity(args.binary.resolve(), base / "ag-review", False, evidence_review=True)
    print("PASS: Antigravity executed in the registered project, rejected a mismatched checkout and completed an evidence review.")
