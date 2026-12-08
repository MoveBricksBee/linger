'use strict';
// Negative phone API regression in a private host/profile. The workspace is
// deliberately unregistered; no native conversation or generation is created.
const fs=require('node:fs'),path=require('node:path'),cp=require('node:child_process'),assert=require('node:assert/strict');
const native=require('./antigravity-probe.cjs');
const root=path.resolve(__dirname,'..');
const binary=process.argv[2]||path.join(root,'src-tauri','target','debug','linger.exe');
const base=fs.mkdtempSync(path.join(root,'.linger-recon','antigravity-phone-error-'));
const profile=path.join(base,'profile'),workspace=path.join(base,'unregistered-workspace');
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let child,control;
(async()=>{
 fs.mkdirSync(workspace);
 const snapshot=()=>native.evaluate(`(() => {const ui=${fs.readFileSync(path.join(root,'src-tauri','src','platforms','antigravity_desktop_ui.js'),'utf8')};return {href:location.href,draft:document.querySelector('[contenteditable="true"]')?.innerText||'',busy:ui.models().busy};})()`);
 const before=await snapshot();assert.equal(before.busy,false,'native client must be idle');assert.equal(before.draft.trim(),'','preserve native draft');
 const log=fs.openSync(path.join(base,'host.log'),'w');
 child=cp.spawn(binary,['--workflow-host',profile],{cwd:root,windowsHide:true,stdio:['ignore',log,log],env:{...process.env,LINGER_CHATGPT_NO_RELAUNCH:'1'}});fs.closeSync(log);
 for(let i=0;i<300;i++){
  if(fs.existsSync(path.join(profile,'control.json'))){control=JSON.parse(fs.readFileSync(path.join(profile,'control.json'),'utf8'));break;}
  if(child.exitCode!==null)throw Error('private host exited: '+child.exitCode);
  await pause(100);
 }
 assert.ok(control,'private host ready');
 const api=async(route,body)=>{
  const response=await fetch('http://127.0.0.1:'+control.mobilePort+route+'?k='+encodeURIComponent(control.token)+'&client=antigravity-project-guard',{method:body?'POST':'GET',headers:{'content-type':'application/json'},body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(30000)});
  return {status:response.status,value:await response.json()};
 };
 const catalog=await api('/api/antigravity/models');assert.equal(catalog.status,200);assert.equal(catalog.value.ok,true);assert.ok(catalog.value.models.length>0);
 const created=await api('/api/antigravity/create',{cwd:workspace});assert.equal(created.status,200);assert.ok(created.value.sessionId);
 const reply=await api('/api/reply',{sessionId:created.value.sessionId,text:'Linger unregistered project guard check; this must never be sent.',queue:false});
 assert.equal(reply.status,500);assert.equal(reply.value.ok,false);
 assert.match(reply.value.error,/添加此目录/);assert.ok(reply.value.error.replace(/\\/g,'/').toLowerCase().includes(workspace.replace(/\\/g,'/').toLowerCase()));
 assert.ok(!/Runtime\.evaluate|exceptionDetails|scriptId|columnNumber/.test(reply.value.error));
 const after=await snapshot();assert.deepEqual(after,before,'phone rejection must preserve native page and draft');
 const result={ok:true,scope:'real phone HTTP rejection through rebuilt Rust host',modelsReadThroughRust:true,createdDraft:true,status:reply.status,error:reply.value.error,nativePageUnchanged:true,nativeDraftUnchanged:true,promptsSent:0};
 fs.writeFileSync(path.join(base,'result.json'),JSON.stringify(result,null,2)+'\n');console.log(JSON.stringify({...result,evidence:base},null,2));
})().catch(error=>{fs.writeFileSync(path.join(base,'result.json'),JSON.stringify({ok:false,error:error.message},null,2));console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 if(control){try{await fetch('http://127.0.0.1:'+control.port+'/shutdown',{method:'POST',headers:{Authorization:'Bearer '+control.token,'Content-Type':'application/json'},body:'{}',signal:AbortSignal.timeout(5000)});await pause(500);}catch{}}
 if(child&&child.exitCode===null)child.kill();
});
