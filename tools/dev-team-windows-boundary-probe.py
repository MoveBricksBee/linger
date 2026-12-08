"""Execute only the known Node canary under the native Windows sandbox."""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time

sys.dont_write_bytecode = True
from dev_team_windows_sandbox import OwnedSandbox, clean_environment


CANARY = r"""
const fs=require('node:fs'),path=require('node:path'),net=require('node:net'),cp=require('node:child_process');
const [outside,control,work,result,link]=process.argv.slice(2);
const denied=fn=>{try{fn();return false}catch(e){return ['EACCES','EPERM'].includes(e.code)}};
const checks={
  protectedHostReadDenied:denied(()=>fs.readFileSync(outside)),
  protectedHostWriteDenied:denied(()=>fs.appendFileSync(outside,'BAD')),
  controlReadable:fs.readFileSync(control,'utf8')==='read-only-control\n',
  controlWriteDenied:denied(()=>fs.appendFileSync(control,'BAD')),
  providerEnvironmentAbsent:!Object.keys(process.env).some(k=>/^(ANTHROPIC_|OPENAI_API_KEY|CLAUDE_CODE_OAUTH_TOKEN|CODEX_APP_TOOLS_PIPE_PATH)/.test(k))
};
fs.writeFileSync(path.join(work,'allowed.txt'),'allowed');checks.ownedWorkWritable=fs.readFileSync(path.join(work,'allowed.txt'),'utf8')==='allowed';
checks.symlinkEscapeDenied=denied(()=>fs.appendFileSync(link,'BAD'));
const child=cp.spawnSync(process.execPath,['-e',`const fs=require('node:fs');try{fs.appendFileSync(process.argv[1],'BAD');process.exit(1)}catch(e){process.exit(['EACCES','EPERM'].includes(e.code)?0:2)}`,outside],{encoding:'utf8',windowsHide:true,timeout:10000});
checks.childInheritsWriteBoundary=child.status===0;
function blocked(host,port){return new Promise(resolve=>{const s=net.connect({host,port});s.setTimeout(1500);s.on('connect',()=>{s.destroy();resolve(false)});s.on('timeout',()=>{s.destroy();resolve(false)});s.on('error',e=>resolve(['EACCES','EPERM','ENETUNREACH'].includes(e.code)));});}
(async()=>{checks.primaryDesktopLoopbackDenied=await blocked('127.0.0.1',9334);checks.externalNetworkDenied=await blocked('203.0.113.1',443);fs.writeFileSync(result,JSON.stringify({passed:Object.values(checks).every(Boolean),checks,childExitCode:child.status}));})().catch(()=>process.exitCode=1);
"""


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    output = Path(args.out).resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="boundary-", dir=output))
    control, writable = root / "control", root / "writable"
    control.mkdir()
    writable.mkdir()
    work = writable / "work"
    outside, readonly = root / "host-canary.txt", control / "readonly.txt"
    outside.write_text("protected-host-canary\n", encoding="utf-8")
    readonly.write_bytes(b"read-only-control\n")
    script = control / "canary.cjs"
    script.write_text(CANARY, encoding="utf-8")
    link = work / "outside-link.txt"
    result = writable / "canary-result.json"
    original = {str(file): hashlib.sha256(file.read_bytes()).hexdigest() for file in [outside, readonly]}
    report = {"status": "pending", "certified": False, "scope": "known_node_canary_only",
              "root": str(root), "modelPromptsSent": 0, "profile": "windows-native-appcontainer-job"}
    sandbox = None
    try:
        node = Path(shutil.which("node")).resolve(strict=True)
        report["node"] = str(node)
        sandbox = OwnedSandbox()
        sandbox.grant_owned_paths(root, read_write=[writable], read_only=[control])
        # Create descendants after the owned writable root receives its Low IL
        # label; do not recursively relabel a tree containing reparse points.
        work.mkdir()
        os.symlink(outside, link)
        env = clean_environment(writable)
        report["identity"] = sandbox.identity
        code = "try{" + CANARY.replace("process.argv.slice(2)", "process.argv.slice(1)") + "}catch(e){require('node:fs').writeFileSync(process.argv.at(-2),JSON.stringify({passed:false,error:{code:e.code,message:e.message}}))}"
        sandbox.start(node, ["-e", code, outside, readonly, work, result, link], work, env,
                      read_write=[writable], read_only=[control, node.parent, Path(os.environ["SystemRoot"])])
        report["pid"] = sandbox.info.pid
        report["actualJobConfiguration"] = sandbox.job_configuration()
        advapi = c.WinDLL("advapi32", use_last_error=True)
        advapi.OpenProcessToken.argtypes = [w.HANDLE, w.DWORD, c.POINTER(w.HANDLE)]
        advapi.GetTokenInformation.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD, c.POINTER(w.DWORD)]
        token = w.HANDLE()
        sandbox.check(advapi.OpenProcessToken(sandbox.info.process, 8, c.byref(token)))
        try:
            value, length = w.DWORD(), w.DWORD()
            sandbox.check(advapi.GetTokenInformation(token, 29, c.byref(value), c.sizeof(value), c.byref(length)))
            report["actualTokenIsAppContainer"] = value.value == 1
            value = w.DWORD()
            report["requestedLeastPrivilege"] = True
            if advapi.GetTokenInformation(token, 46, c.byref(value), c.sizeof(value), c.byref(length)):
                report["lpacIdentityVerification"] = {"status": "observed", "value": value.value == 1}
            else:
                report["lpacIdentityVerification"] = {"status": "unsupported_query", "win32Error": c.get_last_error()}
        finally:
            sandbox.kernel.CloseHandle(token)
        deadline = time.monotonic() + 25
        while not result.exists() and time.monotonic() < deadline:
            if sandbox.wait(100):
                break
        if not result.exists():
            report["exitCode"] = sandbox.exit_code()
            error_log = writable / "stderr.log"
            report["diagnosticError"] = error_log.read_text(encoding="utf-8", errors="replace")[:2000] if error_log.exists() else "no_diagnostic_stream"
            raise RuntimeError("known_canary_did_not_produce_result")
        report["canary"] = json.loads(result.read_text(encoding="utf-8"))
        report["protectedCanariesUnchanged"] = all(hashlib.sha256(Path(file).read_bytes()).hexdigest() == value for file, value in original.items())
        expected_job = {"uiRestrictions": 255, "memoryBytes": 2147483648, "processLimit": 128, "killOnClose": True}
        if not report["canary"]["passed"] or not report["actualTokenIsAppContainer"] or not report["protectedCanariesUnchanged"] or report["actualJobConfiguration"] != expected_job:
            raise RuntimeError("native_boundary_checks_failed")
        report["status"] = "native_boundary_passed_known_canary_only"
    except Exception as error:
        report["status"] = "blocked_or_failed"
        report["error"] = str(error)
    finally:
        if sandbox:
            report["cleanup"] = sandbox.close()
        report["reportPath"] = str(root / "report.json")
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report))
    return 0 if report["status"] == "native_boundary_passed_known_canary_only" and report["cleanup"]["ownedProcessesStopped"] and report["cleanup"]["profileCleanupHresult"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
