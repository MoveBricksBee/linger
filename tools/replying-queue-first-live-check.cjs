// Read-only deployment identity/preservation check; never sends a prompt.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const out=path.resolve('.linger-recon/replying-queue-first-20261111');
const phase=process.argv[2]||'after';
(async()=>{
 const instance=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/instance-release.json'),'utf8'));
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
 try{
  let page;
  for(const candidate of await browser.pages())if(/^http:\/\/tauri.localhost\//.test(candidate.url())&&await candidate.evaluate(async()=> (await __TAURI_INTERNALS__.invoke('get_state')).bridgePort).catch(()=>0)===instance.port){page=candidate;break;}
  assert.ok(page,'Exact release backend is visible');
  const report=await page.evaluate(async()=>{
   const state=await __TAURI_INTERNALS__.invoke('get_state');
   return {bridgePort:state.bridgePort,viewport:[innerWidth,innerHeight,devicePixelRatio],
    sessions:state.sessions.map(s=>({id:s.id,messages:(s.messages||[]).map(m=>m.id)})),
    queue:JSON.parse(localStorage.getItem('linger.desktopOutbox.v1')||'{}'),
    shell:await (await fetch('/assets/AppShell-BD2qs8dX.js')).text()};
  });
  report.pid=instance.pid;
  if(phase==='after'){
   assert.equal(report.shell,fs.readFileSync(path.resolve('frontend/assets/AppShell-BD2qs8dX.js'),'utf8'),'Embedded desktop asset is current');
   const state=await page.evaluate(async()=>await __TAURI_INTERNALS__.invoke('get_state'));
   const mobileSyncPort=state.settings.mobileSyncPort;
   if(mobileSyncPort){
    const response=await fetch('http://127.0.0.1:'+mobileSyncPort+'/app.js',{signal:AbortSignal.timeout(5000)});
    assert.equal(await response.text(),fs.readFileSync(path.resolve('src-tauri/src/mobile/web/app.js'),'utf8'),'Embedded phone asset is current');
    report.mobilePort=mobileSyncPort;
   }
   const before=JSON.parse(fs.readFileSync(path.join(out,'live-before.json'),'utf8'));
   for(const session of before.sessions){
    const current=report.sessions.find(row=>row.id===session.id);assert.ok(current,'Preserved session '+session.id);
    for(const id of session.messages)assert.ok(current.messages.includes(id),'Preserved message '+id);
   }
   for(const [id,items] of Object.entries(before.queue))for(const item of items)assert.ok((report.queue[id]||[]).some(row=>row.deliveryId===item.deliveryId),'Preserved queued intent');
   report.preservationPassed=true;
  }
  delete report.shell;
  // Persist queue identities, without copying user prompts into diagnostics.
  report.queue=Object.fromEntries(Object.entries(report.queue).map(([id,rows])=>[id,rows.map(row=>({deliveryId:row.deliveryId}))]));
  fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'live-'+phase+'.json'),JSON.stringify(report,null,2));
  console.log(JSON.stringify({phase,pid:report.pid,bridgePort:report.bridgePort,mobilePort:report.mobilePort,sessions:report.sessions.length,preservationPassed:report.preservationPassed,viewport:report.viewport}));
 }finally{browser.disconnect();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
