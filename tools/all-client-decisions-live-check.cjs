// Read-only: identify the running backend before comparing its selected artifact.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),os=require('node:os');
const {execFileSync}=require('node:child_process');
const option=name=>{const i=process.argv.indexOf(name);return i<0?null:process.argv[i+1]};
function owner(port){
  assert.ok(Number.isInteger(port)&&port>0&&port<65536,'valid listener port required');
  if(process.platform==='win32'){
    const script=`$ids=@(Get-NetTCPConnection -LocalPort ${port} -State Listen -ErrorAction Stop | Select-Object -ExpandProperty OwningProcess -Unique); if($ids.Count -ne 1){throw 'ambiguous listener'}; Get-CimInstance Win32_Process -Filter ('ProcessId = '+$ids[0]) | Select-Object ProcessId,ExecutablePath | ConvertTo-Json -Compress`;
    const p=JSON.parse(execFileSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',script],{encoding:'utf8',windowsHide:true,timeout:10000}));
    return {pid:p.ProcessId,executable:p.ExecutablePath};
  }
  const ids=[...new Set(execFileSync('lsof',['-nP',`-iTCP:${port}`,'-sTCP:LISTEN','-t'],{encoding:'utf8',windowsHide:true,timeout:10000}).trim().split(/\s+/))];
  assert.equal(ids.length,1,'unique listener owner required');assert.match(ids[0],/^\d+$/);
  return {pid:Number(ids[0]),executable:execFileSync('ps',['-p',ids[0],'-o','comm='],{encoding:'utf8',windowsHide:true,timeout:10000}).trim()};
}
(async()=>{
  assert.ok(option('--executable'),'--executable <running binary> is required');
  const executable=fs.realpathSync(path.resolve(option('--executable')));
  const dataDir=option('--data-dir')||(process.platform==='darwin'?path.join(os.homedir(),'Library/Application Support/com.linger.app'):path.join(process.env.APPDATA||'','com.linger.app'));
  const settings=JSON.parse(fs.readFileSync(path.join(dataDir,'settings.json'),'utf8'));
  const bridgePort=Number(option('--bridge-port')||fs.readFileSync(path.join(os.homedir(),'.cursor/linger-bridge.port'),'utf8').trim());
  const bridge=owner(bridgePort),phone=owner(Number(settings.mobileSyncPort));
  assert.equal(bridge.pid,phone.pid,'bridge and phone must belong to the same backend');
  const actual=fs.realpathSync(bridge.executable);
  assert.equal(process.platform==='win32'?actual.toLowerCase():actual,process.platform==='win32'?executable.toLowerCase():executable,'selected artifact is not the running backend');
  const binary=fs.readFileSync(executable);
  for(const file of ['src-tauri/src/platforms/desktop_decisions_ui.js','src-tauri/src/platforms/chatgpt_decisions_ui.js','src-tauri/src/mobile/web/app.js']){
    assert.ok(binary.includes(fs.readFileSync(path.join(__dirname,'..',file))),'Installed artifact matches '+file);
  }
  const base='http://127.0.0.1:'+settings.mobileSyncPort,auth=new URLSearchParams({k:settings.mobileSyncToken});
  const connection=await fetch(base+'/api/connection?'+auth,{signal:AbortSignal.timeout(5000)});assert.equal(connection.status,200);
  const metadata=await connection.json();assert.ok(metadata.workspaceId&&metadata.capabilities?.includes('workspace-guard-v1'));
  auth.set('workspaceId',metadata.workspaceId);auth.set('generation',String(metadata.generation));
  const response=await fetch(base+'/api/state?'+auth);assert.equal(response.status,200);const state=await response.json();
  const source=await(await fetch(base+'/app.js')).text();assert.equal(source,fs.readFileSync(path.join(__dirname,'../src-tauri/src/mobile/web/app.js'),'utf8'));
  const options={method:'POST',headers:{'content-type':'application/json'},body:'{}'};
  assert.equal((await fetch(base+'/api/decision',options)).status,401);
  assert.equal((await fetch(base+'/api/decision?'+auth,options)).status,400);
  console.log(JSON.stringify({ok:true,platform:process.platform,executable,pid:bridge.pid,bridgePort,installedArtifactsMatch:true,phoneDecisionRoute:true,sessions:state.sessions.length,promptsSent:0,decisionsSubmitted:0}));
})().catch(error=>{console.error(error.message);process.exitCode=1});
