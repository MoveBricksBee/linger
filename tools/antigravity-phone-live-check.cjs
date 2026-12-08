'use strict';
// One minimal real generation through the phone HTTP API; removes only its row.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const native=require('./antigravity-probe.cjs');
const settings=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/settings.json'),'utf8'));
const origin='http://127.0.0.1:'+settings.mobileSyncPort,key=encodeURIComponent(settings.mobileSyncToken);
const client='antigravity-phone-live-'+Date.now(),connection=new AbortController();
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
async function api(route,body){const response=await fetch(origin+route+(route.includes('?')?'&':'?')+'k='+key+'&client='+client,{method:body?'POST':'GET',headers:body?{'content-type':'application/json'}:undefined,body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(60000)});const value=await response.json();if(!response.ok||value.ok===false)throw Error(value.error||route+' rejected');return value;}
(async()=>{
 for(let i=0;i<60;i++){try{await api('/api/state');break;}catch(error){if(i===59)throw error;await pause(500);}}
 const before=await native.evaluate('({href:location.href,draft:document.querySelector(\'[contenteditable=true]\')?.innerText||\'\'})');
 assert.equal(before.draft.trim(),'','Protect native draft');
 const catalog=await api('/api/antigravity/models');assert.ok(!catalog.busy);
 const model=catalog.models.find(m=>m.id===catalog.model&&!m.disabled&&m.usedPercent<100)||catalog.models.find(m=>!m.disabled&&m.usedPercent<100);assert.ok(model);
 let sessionId='';
 try{
  const events=await fetch(origin+'/api/events?k='+key+'&client='+client,{signal:connection.signal});assert.ok(events.ok);await events.body.getReader().read();
  const created=await api('/api/antigravity/create',{cwd:path.join(__dirname,'..'),model:model.id});sessionId=created.sessionId;assert.ok(sessionId);
  const reply=await api('/api/reply',{sessionId,text:'请仅回复“Linger 手机功能检查通过”。不要运行命令或读写文件，按既有 Linger 规则结束。',queue:false});assert.ok(reply.ok&&!reply.queued);
  let frame,ready=false;for(let i=0;i<120;i++){frame=await api('/api/state');if(frame.waitSnapshot?.sessionQueueCounts?.[sessionId]>0){ready=true;break}await pause(500);}
  assert.ok(ready,'Wait stays on phone-created project draft');
  const row=frame.sessions.find(s=>s.id===sessionId);assert.equal(row.workspaceSource,'authoritative');
  const mirror=await api('/api/mirror/subscribe',{composerId:sessionId,feed:'phone-live-check'});assert.ok(mirror.steps.length>0);await api('/api/mirror/unsubscribe',{composerId:sessionId,feed:'phone-live-check'});
  console.log(JSON.stringify({ok:true,phoneCreate:true,phoneSend:true,waitBoundToDraft:true,authoritativeProject:true,executionSteps:mirror.steps.length,promptsSent:1}));
 }finally{
  if(sessionId){await api('/api/stop',{sessionId}).catch(()=>{});await api('/api/sessions/delete',{sessionIds:[sessionId]}).catch(()=>{});}
  const thread=/\/c\/([a-f0-9-]{36})/.exec(before.href)?.[1];if(thread)await native.evaluate('(()=>{const a=Array.from(document.querySelectorAll("a[href]")).find(a=>a.getAttribute("href")==='+JSON.stringify('/c/'+thread)+');a?.click();return !!a})()').catch(()=>{});
  connection.abort();
 }
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
