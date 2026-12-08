'use strict';
// Live empty creation/model checks plus an optional minimal Antigravity send.
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const anti=require('./antigravity-probe.cjs');
const settings=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/settings.json'),'utf8'));
const origin='http://127.0.0.1:'+settings.mobileSyncPort, key=encodeURIComponent(settings.mobileSyncToken), cwd=path.join(__dirname,'..');
const pause=ms=>new Promise(r=>setTimeout(r,ms));
let liveStage='startup';
async function api(route,body){const response=await fetch(origin+route+(route.includes('?')?'&':'?')+'k='+key,{method:body?'POST':'GET',headers:body?{'content-type':'application/json'}:undefined,body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(60000)});const value=await response.json();if(!response.ok||value.ok===false)throw Error(value.error||route+' rejected');return value;}
(async()=>{
 for(let attempt=0;attempt<60;attempt++){try{const response=await fetch('http://127.0.0.1:9336/json/version',{signal:AbortSignal.timeout(1000)});if(response.ok)break;}catch{}await pause(500);}
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null}),created=[];
 let page;for(let attempt=0;attempt<60;attempt++){page=(await browser.pages()).find(p=>/^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(p.url()));if(page)break;await pause(500);}if(!page){browser.disconnect();throw Error('Linger main page unavailable');}
 await page.bringToFront();
 const invoke=(cmd,args={})=>{liveStage=cmd;if(process.argv.includes('--verbose'))console.log('live: '+cmd);return page.evaluate((cmd,args)=>window.__TAURI_INTERNALS__.invoke(cmd,args),cmd,args);};
 const original=await invoke('get_state'), nativeBefore=await anti.evaluate('({href:location.href,model:document.querySelector(\'button[aria-label^="Select model"]\')?.getAttribute("aria-label"),draft:document.querySelector(\'[contenteditable="true"]\')?.innerText||""})');
 let sent=0,mirrorSteps=0;
 try{
  const kiro=await invoke('linger_acp_compose_models',{engine:'kiro'}),antiCatalog=await invoke('linger_get_antigravity_status');
  assert.ok(kiro.models.length>0&&antiCatalog.models.length>0);
  const antiModel=antiCatalog.models.find(m=>m.id===antiCatalog.model&&!m.disabled&&m.usedPercent<100)||antiCatalog.models.find(m=>!m.disabled&&m.usedPercent<100);assert.ok(antiModel,'Antigravity model with quota');
  for(const engine of ['kiro','antigravity']){
   const model=engine==='kiro'?kiro.models[0].id:antiModel.id;
   const command=engine==='kiro'?'linger_create_acp_session':'linger_create_antigravity_session';
   const pc=await invoke(command,{engine,cwd,model});assert.ok(pc.sessionId);created.push(pc.sessionId);
   const phone=await api('/api/'+engine+'/create',{cwd,model});assert.ok(phone.sessionId);assert.notEqual(phone.sessionId,pc.sessionId);created.push(phone.sessionId);
   for(const sid of [pc.sessionId,phone.sessionId]){
    const snapshot=await invoke('linger_get_session_model',{sessionId:sid});assert.equal(snapshot.engine,engine);assert.equal(snapshot.model,model);
    let rejected=false;try{await invoke('linger_set_session_model',{sessionId:sid,model:'fixture-invalid-model',effort:''})}catch{rejected=true}assert.ok(rejected,'Invalid model must fail');
    assert.equal((await invoke('linger_get_session_model',{sessionId:sid})).model,model,'Rejected setting preserves model');
   }
  }
  const workspaces=await invoke('linger_list_session_workspaces');for(const id of created){const row=workspaces.find(s=>s.id===id);assert.equal(row.workspaceSource,'authoritative');assert.equal(row.workspace.toLowerCase().replace(/\\/g,'/'),cwd.toLowerCase().replace(/\\/g,'/'));}
  assert.equal((await anti.evaluate('location.href')),nativeBefore.href,'Empty drafts do not navigate Antigravity');
  const existing=original.sessions.find(s=>(s.platform||s.extra?.platform)==='antigravity'&&/^antigravity-[a-f0-9-]{36}$/i.test(s.id));
  if(existing){const snapshot=await invoke('mirror_subscribe',{composerId:existing.id,feed:'owned-live-check'});mirrorSteps=snapshot.steps?.length||0;assert.ok(mirrorSteps>0,'Real Antigravity transcript is visible');await invoke('mirror_unsubscribe',{composerId:existing.id,feed:'owned-live-check'});}
  if(process.argv.includes('--send')){
   assert.equal(nativeBefore.draft.trim(),'','Native input must be empty');
   const sid=created.find(id=>id.startsWith('antigravity-'));
   await page.bringToFront();
   const delivered=await invoke('submit_reply',{sessionId:sid,text:'请仅回复“Linger 功能检查通过”。不要运行命令或读写文件，按既有 Linger 规则结束。'});assert.ok(delivered,'Native send accepted');sent=1;
   let ready=false;for(let attempt=0;attempt<120;attempt++){const state=await api('/api/state');if(state.waitSnapshot?.sessionQueueCounts?.[sid]>0){ready=true;break}await pause(500)}
   assert.ok(ready,'Answer wait returns to the same project draft');
   const snapshot=await invoke('mirror_subscribe',{composerId:sid,feed:'owned-live-check'});assert.ok(snapshot.steps?.length>0,'New real execution is mirrored');await invoke('mirror_unsubscribe',{composerId:sid,feed:'owned-live-check'});
  }
  let quota;for(let attempt=0;attempt<30;attempt++){quota=(await api('/api/state')).accountQuota;if(typeof quota?.kiro?.usedPercent==='number'&&quota?.antigravity?.models?.length)break;await pause(1000)}
  assert.equal(typeof quota.kiro.usedPercent,'number');assert.ok(quota.antigravity.models.length>0);
  console.log(JSON.stringify({ok:true,kiroModels:kiro.models.length,antigravityModels:antiCatalog.models.length,pcCreated:2,phoneCreated:2,projectStamps:created.length,antigravityHistorySteps:mirrorSteps,kiroUsage:{used:quota.kiro.used,limit:quota.kiro.limit,usedPercent:quota.kiro.usedPercent},antigravityQuotaRows:quota.antigravity.models.length,promptsSent:sent}));
 }catch(error){const diagnostic=await anti.evaluate(`({href:location.href,inputLength:(document.querySelector('[contenteditable=true]')?.innerText||'').length,sendDisabled:document.querySelector('button[aria-label="Send message"]')?.disabled})`).catch(()=>null);console.error({native:diagnostic});throw Error(liveStage+': '+(error?.message||error));}finally{
  // Only rows created by this script are removed. Restore the prior native page.
  if(sent)await anti.evaluate('(()=>{document.querySelector(\'button[aria-label="Stop execution"]\')?.click();return true})()').catch(()=>{});
  for(const id of created)await invoke('delete_session',{id}).catch(()=>{});
  if(original.activeSessionId)await invoke('set_active_session',{id:original.activeSessionId}).catch(()=>{});
  const thread=/\/c\/([a-f0-9-]{36})/.exec(nativeBefore.href)?.[1];if(thread)await anti.evaluate('(()=>{const link=Array.from(document.querySelectorAll("a[href]")).find(n=>n.getAttribute("href")==='+JSON.stringify('/c/'+thread)+');link?.click();return !!link})()').catch(()=>{});
  browser.disconnect();
 }
})().catch(error=>{console.error(error.stack||error);process.exitCode=1;});
