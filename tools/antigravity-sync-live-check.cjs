'use strict';
// Read-only native/phone verification. Subscriptions use temporary feed IDs; no prompts or preferences change.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const settings=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/settings.json'),'utf8'));
const origin='http://127.0.0.1:'+settings.mobileSyncPort,key=encodeURIComponent(settings.mobileSyncToken);
const client='antigravity-sync-readonly-'+Date.now(), connection=new AbortController();
const phoneOnly=process.argv.includes('--phone-only');
async function api(route,body){
 const response=await fetch(origin+route+'?k='+key+'&client='+client,{method:body?'POST':'GET',headers:body?{'content-type':'application/json'}:undefined,body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(30000)});
 assert.ok(response.ok,route+' response');return response.json();
}
(async()=>{
 const events=await fetch(origin+'/api/events?k='+key+'&client='+client,{signal:connection.signal});assert.ok(events.ok);
 const reader=events.body.getReader();await reader.read();
 let browser;
 try {
 const frame=await api('/api/state');
 // The phone projection intentionally omits native binding metadata.
 const saved=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/sessions.json'),'utf8'));
 const bound=new Set(saved.sessions.filter(s=>s.platform==='antigravity'&&s.antigravityConversationId).map(s=>s.id));
 const rows=frame.sessions.filter(s=>s.platform==='antigravity'&&/^mcp-\d+-\d+$/.test(s.id)&&bound.has(s.id));
 assert.ok(rows.length,'Recovered legacy Antigravity rows exist');
 if(!phoneOnly)browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+(process.argv.find(s=>/^\d+$/.test(s))||'9336'),defaultViewport:null});
 const subscribed=[],feed='antigravity-sync-readonly-'+Date.now();let page;
 const invoke=(cmd,args={})=>page.evaluate((cmd,args)=>window.__TAURI_INTERNALS__.invoke(cmd,args),cmd,args);
 try{
  if(browser){page=(await browser.pages()).find(p=>/^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(p.url()));assert.ok(page,'Native main WebView');}
  const workspaces=page?await invoke('linger_list_session_workspaces'):null,results=[];
  for(const row of rows){
   assert.equal(row.workspaceSource,'authoritative');assert.ok(row.workspace);
   if(workspaces){const pc=workspaces.find(s=>s.id===row.id);assert.equal(pc.workspaceSource,'authoritative');assert.equal(pc.workspace,row.workspace);}
   const desktop=page?await invoke('mirror_subscribe',{composerId:row.id,feed}):null;subscribed.push(row.id);
   const phone=await api('/api/mirror/subscribe',{composerId:row.id,feed});
   assert.ok(phone.steps.length>0,'Phone has execution steps');
   if(desktop){assert.ok(desktop.steps.length>0,'Native IPC has execution steps');assert.deepEqual(phone.order,desktop.order,'Native IPC and phone share mirror order');assert.deepEqual(phone.steps.map(s=>s.bubbleId),desktop.steps.map(s=>s.bubbleId));}
   results.push({session:row.id,authoritativeProject:true,desktopSteps:desktop?.steps.length??null,phoneSteps:phone.steps.length});
  }
  const result={ok:true,nativeIpcVerified:!!page,rows:results,promptsSent:0,preferencesChanged:false};
  const out=path.join(__dirname,'../.linger-recon/antigravity-sync-check');fs.mkdirSync(out,{recursive:true});
  fs.writeFileSync(path.join(out,'live.json'),JSON.stringify(result,null,2)+'\n');console.log(JSON.stringify(result));
 }finally{
  for(const id of subscribed){if(page)await invoke('mirror_unsubscribe',{composerId:id,feed}).catch(()=>{});await api('/api/mirror/unsubscribe',{composerId:id,feed}).catch(()=>{});}
  if(browser)browser.disconnect();
 }
 }finally{connection.abort();await reader.cancel().catch(()=>{});}
})().catch(error=>{console.error(error.message);process.exitCode=1;});
