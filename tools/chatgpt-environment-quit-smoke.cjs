// Execute the shipped exit script against an isolated Electron fixture only.
// The real desktop and its agents are never selected or stopped.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const {spawn, execFile} = require('node:child_process');
const {promisify} = require('node:util');
const run = promisify(execFile);
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop.rs'), 'utf8');
const script = source.match(/const WINDOWS_CHATGPT_QUIT_SCRIPT: &str = r#"([\s\S]*?)"#;/)?.[1];
assert.ok(script, 'Use the production quit script');
const electron = process.env.LINGER_TEST_ELECTRON && path.resolve(process.env.LINGER_TEST_ELECTRON);
assert.ok(electron && fs.existsSync(electron), 'Set LINGER_TEST_ELECTRON to an existing Electron executable');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-quit-smoke-'));
const fixture = path.join(dir, 'main.cjs');
const ready = path.join(dir, 'ready');
fs.writeFileSync(fixture, `
const {app,BrowserWindow}=require('electron'),fs=require('node:fs');
app.setPath('userData',${JSON.stringify(path.join(dir,'profile'))});
app.whenReady().then(()=>{
  const w=new BrowserWindow({show:false});
  w.on('close',e=>{e.preventDefault();w.hide();});
  const agent=require('node:child_process').spawn(${JSON.stringify(process.execPath)},['-e','setInterval(()=>{},1000)'],{windowsHide:true,detached:true,stdio:'ignore'});
  agent.unref();
  fs.writeFileSync(${JSON.stringify(ready)},JSON.stringify({pid:process.pid,agentPid:agent.pid}));
});
`);
let child, agentPid;
(async()=>{
  try {
    const env={...process.env}; delete env.ELECTRON_RUN_AS_NODE;
    child = spawn(electron, [fixture], {windowsHide:true, stdio:['ignore','ignore','pipe'], env});
    let stderr=''; child.stderr.on('data',chunk=>{stderr+=chunk;});
    const exited = new Promise(resolve=>child.once('exit',(code,signal)=>resolve({code,signal})));
    for(let i=0;i<100&&!fs.existsSync(ready);i++) await new Promise(r=>setTimeout(r,100));
    assert.ok(fs.existsSync(ready), 'Isolated desktop fixture ready: '+stderr);
    const fixtureState = JSON.parse(fs.readFileSync(ready,'utf8'));
    const pid = fixtureState.pid; agentPid=fixtureState.agentPid;
    assert.equal(pid,child.pid);
    assert.doesNotThrow(()=>process.kill(agentPid,0),'Child agent starts before restart');
    const runner = path.join(dir,'exit.ps1');
    // Reject helpers and a different install before invoking taskkill. If the
    // predicate regresses, an invalid PID causes the script to fail the test.
    fs.writeFileSync(runner, `
function Get-CimInstance {
  [pscustomobject]@{ProcessId=${pid};CommandLine='ChatGPT.exe';ExecutablePath=$env:LINGER_CHATGPT_QUIT_EXE}
  [pscustomobject]@{ProcessId=2147483647;CommandLine='ChatGPT.exe --type=renderer';ExecutablePath=$env:LINGER_CHATGPT_QUIT_EXE}
  [pscustomobject]@{ProcessId=2147483647;CommandLine='ChatGPT.exe --type utility';ExecutablePath=$env:LINGER_CHATGPT_QUIT_EXE}
  [pscustomobject]@{ProcessId=2147483647;CommandLine='ChatGPT.exe';ExecutablePath='C:\\other\\ChatGPT.exe'}
  [pscustomobject]@{ProcessId=2147483647;CommandLine=$null;ExecutablePath=$env:LINGER_CHATGPT_QUIT_EXE}
}
${script}`);
    await run('powershell.exe',['-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',runner],
      {windowsHide:true,timeout:15000,env:{...process.env,LINGER_CHATGPT_QUIT_EXE:electron}});
    let timeout;
    const result=await Promise.race([exited,new Promise((_,reject)=>{timeout=setTimeout(()=>reject(Error('Confirmed restart left the hidden main process alive')),5000);})]).finally(()=>clearTimeout(timeout));
    assert.doesNotThrow(()=>process.kill(agentPid,0),'Child agent survives the main process restart');
    console.log(JSON.stringify({ok:true,fixturePid:pid,exit:result,checks:['hidden Electron main exits','child agent survives','renderer excluded','utility excluded','different install excluded','unknown command line excluded'],liveClientTouched:false}));
  } finally {
    if(child&&child.exitCode===null&&child.signalCode===null) child.kill();
    if(agentPid) {try {process.kill(agentPid);} catch {}}
    // Keep the private fixture directory for failure diagnostics; no live files.
  }
})().catch(e=>{console.error(e);process.exitCode=1;});
