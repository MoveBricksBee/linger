// Verify the installed PC/phone wiring. Every resume request is checkOnly;
// this probe never asks a model to continue a real task or prints pairing keys.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const dir=path.resolve(process.argv[2]||path.join(__dirname,'../output/chatgpt-resume-20261116'));
const read=name=>JSON.parse(fs.readFileSync(path.join(dir,name),'utf8').replace(/^\uFEFF/,''));
(async()=>{
 const own=read('after-launch.json');assert.deepEqual(own.otherLinger,[]);
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
 let data,page,pcGuard=false,pcCheck=null,checkedCandidate,viewport;
 try{
  for(const p of await browser.pages()){
   if(!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()))continue;
   const candidate=await p.evaluate(async()=>({bridgePort:(await __TAURI_INTERNALS__.invoke('get_state')).bridgePort}));
   if(own.ports.includes(candidate.bridgePort)){page=p;break;}
  }
  assert.ok(page,'Native page belongs to the intended backend');
  await page.waitForFunction(()=>window.lingerChatgptResume&&document.querySelector('.linger-task-resume-host'),{timeout:15000});
  data=await page.evaluate(async()=>{
   const s=await __TAURI_INTERNALS__.invoke('get_state'),statuses=s.waitSnapshot?.sessionRuntimeStatuses||{};
   const markers=s.sessions.filter(row=>row.chatgptPausedTurn);
   return{bridgePort:s.bridgePort,bridgeConnected:s.bridgeConnected,active:Object.values(statuses).filter(v=>v.status==='replying').length,
    paused:markers.length,candidates:markers.filter(row=>row.chatgptPausedTurn.phase==='paused'&&!row.sessionAutonomyMode&&!row.teamDecisionOnly)
     .filter(row=>window.lingerChatgptResume.view({session:row,status:statuses[row.id]?.status})).slice(0,3)
     .map(row=>({sessionId:row.id,pauseId:row.chatgptPausedTurn.id})),mobile:await __TAURI_INTERNALS__.invoke('mobile_sync_status'),
    uiReady:typeof window.lingerChatgptResume.create==='function',liveCode:window.lingerChatgptResume.create.toString().includes('serverPhase')};
  });
  assert.ok(data.uiReady&&data.liveCode,'Current recovery widget is loaded');
  pcGuard=await page.evaluate(async()=>{try{await __TAURI_INTERNALS__.invoke('resume_chatgpt_task',{sessionId:'missing-resume-probe',pauseId:'probe-only',checkOnly:true});return false;}catch(e){return String(e).includes('会话不存在');}});
  assert.ok(pcGuard,'Native resume command rejects a missing session');
  for(const q of data.candidates){
   pcCheck=await page.evaluate(async q=>{try{return await __TAURI_INTERNALS__.invoke('resume_chatgpt_task',{...q,checkOnly:true});}catch(e){return{blocked:true};}},q);
   if(pcCheck?.ready||pcCheck?.resumed){checkedCandidate=q;break;}
  }
  viewport=await page.evaluate(async()=>{const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});return{width:innerWidth,height:innerHeight,dpr:devicePixelRatio,native,fits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3};});
  assert.ok(viewport.fits);
 }finally{browser.disconnect();}
 const mobile=data.mobile;assert.ok(mobile.running&&own.ports.includes(mobile.boundPort),'Phone HTTP server belongs to the intended process');
 const base='http://127.0.0.1:'+mobile.boundPort,assets={};
 for(const [url,file] of [['/format-assets/linger-chatgpt-resume.js',path.resolve(__dirname,'../frontend/assets/linger-chatgpt-resume.js')],['/format-assets/linger-chatgpt-resume.css',path.resolve(__dirname,'../frontend/assets/linger-chatgpt-resume.css')],['/app.js',path.join(dir,'phone-web/app.js')]]){
  const response=await fetch(base+url,{signal:AbortSignal.timeout(10000)});assert.equal(response.status,200);
  const bytes=Buffer.from(await response.arrayBuffer());assert.equal(crypto.createHash('sha256').update(bytes).digest('hex'),crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex'),'Installed phone resource matches the validated package: '+url);assets[url]=true;
 }
 const markup=await(await fetch(base+'/',{signal:AbortSignal.timeout(10000)})).text();assert.ok(markup.includes('id="task-resume"'));
 let phoneApi='e2ee-required',phoneCheck=null;
 if(!mobile.e2eeRequired&&mobile.pairUrl){
  const pair=new URL(mobile.pairUrl),key=pair.searchParams.get('k')||new URLSearchParams(pair.hash.slice(1)).get('k');
  assert.ok(key,'Private loopback pairing key is available');
  const connection=await(await fetch(base+'/api/connection?k='+encodeURIComponent(key),{signal:AbortSignal.timeout(10000)})).json();
  const auth=new URLSearchParams({k:key,workspaceId:connection.workspaceId||'',generation:String(connection.generation??'')});
  const post=body=>fetch(base+'/api/chatgpt/resume?'+auth.toString(),{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({...body,checkOnly:true}),signal:AbortSignal.timeout(10000)});
  const response=await post({sessionId:'missing-resume-probe',pauseId:'probe-only'}),value=await response.json();
  assert.equal(response.status,409);assert.equal(value.deliveryRejected,true);assert.ok(value.error.includes('会话不存在'));phoneApi='authenticated-guard-passed';
  if(checkedCandidate){const positive=await post(checkedCandidate);assert.equal(positive.status,200);phoneCheck=await positive.json();assert.ok(phoneCheck.ready||phoneCheck.resumed);}
 }
 const report={ok:true,pid:own.pid,bridgePort:data.bridgePort,bridgeConnected:data.bridgeConnected,active:data.active,paused:data.paused,pcGuard,pcCheck,
  phoneApi,phoneCheck,phoneAssets:assets,phoneMarkup:true,viewport,modelPromptsSent:0,chatgptRestarted:false};
 fs.writeFileSync(path.join(dir,'loaded-live.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report,null,2));
})().catch(e=>{console.error(e.name+': '+String(e.message).replace(/([?&#](?:k|s|token)=)[^&\s]+/g,'$1[redacted]'));process.exitCode=1;});
