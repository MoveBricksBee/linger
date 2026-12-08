// Deterministic idle-paint races against real phone resources. No model calls.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),{pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const host=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('\n(async()=>'))+`
 return {server,streams,errors,sid,other,emitState,releaseViews,releaseSends,releaseImages,
  configure(map){files=map;},messages(value){messages=value;runtime='waitingUser';steps=[];}};
`)(require,__dirname);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const out=path.resolve(process.argv.slice(2).find(arg=>!arg.startsWith('--'))||path.join(__dirname,'../output/mobile-history-paint-20261115/local'));
const appFile=process.argv.find(arg=>arg.startsWith('--app-file='))?.slice(11);
const resourceDir=process.argv.find(arg=>arg.startsWith('--resource-dir='))?.slice(15);
const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const report={startedAt:new Date().toISOString(),appFile:appFile||'source',cases:[],promptsSent:0};
let browser,active;
const seed=()=>Array.from({length:42},(_,i)=>({id:'history-'+i,role:i%2?'assistant':'user',body:'历史记录 '+i,ts:1700000000000+i}));
const cases=['same-frame','append-before-idle','trim-before-idle','replace-before-idle','leave-reenter','switch-session','switch-away-back','long-open'];
const selected=process.argv.find(arg=>arg.startsWith('--case='))?.slice(7);
const measureOnly=process.argv.includes('--measure-only');
const longRows=()=>Array.from({length:320},(_,i)=>({
  id:'history-'+i,role:i%2?'assistant':'user',ts:1700000000000+i,
  body:i%2?'## Reply '+i+'\n\n'+('- **Result** with an explanation and `inline code`.\n').repeat(12):'Question '+i,
}));
(async()=>{
 fs.mkdirSync(out,{recursive:true});
 const files=(await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles();
 if(resourceDir)for(const [route] of files){const file=path.resolve(resourceDir,route.slice(1));if(fs.existsSync(file))files.set(route,file);}
 if(appFile)files.set('/app.js',path.resolve(appFile));host.configure(files);
 report.appHash=require('node:crypto').createHash('sha256').update(fs.readFileSync(files.get('/app.js'))).digest('hex');
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 for(const scenario of selected?[selected]:cases){
  assert.ok(cases.includes(scenario),'Unknown history scenario');
  let rows=scenario==='long-open'?longRows():seed();
  if(scenario==='replace-before-idle')rows.at(-1).body='A'.repeat(9000);
  host.messages(rows);const context=await browser.createBrowserContext(),page=await context.newPage();active=page;
  page.setDefaultTimeout(10000);page.on('pageerror',error=>host.errors.push(error.message));
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  await page.evaluateOnNewDocument(useNativeIdle=>{
   localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt');
   if(useNativeIdle)return;
   const jobs=new Map();let next=1;
   const count=()=>document.querySelectorAll('#messages > .msg:not(.msg-pending)').length;
   window.__historyIdle={jobs,trace:[],batchSizes:[],flush:()=>{let called=0;for(let round=0;round<500&&jobs.size;round++){const current=[...jobs.values()];jobs.clear();for(const callback of current){const before=count();called++;callback({didTimeout:true,timeRemaining:()=>50});window.__historyIdle.batchSizes.push(count()-before);}}return called;}};
   window.requestIdleCallback=callback=>{const id=next++;jobs.set(id,callback);return id;};window.cancelIdleCallback=id=>jobs.delete(id);
   new MutationObserver(()=>{
    const ids=Array.from(document.querySelectorAll('#messages > .msg:not(.msg-pending)')).map(row=>row.dataset.msgId);
    if(ids.length)window.__historyIdle.trace.push({count:ids.length,duplicateIds:ids.filter((id,index)=>ids.indexOf(id)!==index)});
   }).observe(document,{childList:true,subtree:true});
  },measureOnly && scenario==='long-open');
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  const tap=selector=>page.$eval(selector,node=>node.click());
  const enter=async id=>{await page.waitForSelector('.session-item[data-session-id="'+id+'"]');await tap('.session-item[data-session-id="'+id+'"]');await page.waitForSelector('#chat-screen:not([hidden])');};
  const back=async()=>{await tap('#back-btn');await page.waitForSelector('#list-screen:not([hidden])');await wait(30);};
  if(scenario==='long-open'){
   const timings=[];
   for(const opening of ['cold','reopen','cached']){
    await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');
    timings.push(await page.evaluate(async(id,nativeIdle)=>{
     const start=performance.now(), box=document.getElementById('messages');
     document.querySelector('.session-item[data-session-id="'+id+'"]').click();
     return new Promise((resolve,reject)=>{
      let first;
      function sample(){
       const last=box.querySelector('[data-msg-id="history-319"]');
       const bounds=box.getBoundingClientRect();
       const count=box.querySelectorAll(':scope > .msg').length;
       if(!first && last && bounds.height && last.getBoundingClientRect().top<bounds.bottom && last.getBoundingClientRect().bottom>bounds.top)
        first={ms:Math.round(performance.now()-start),rows:count};
       if(first && (!nativeIdle || count===320)){
        resolve(nativeIdle?{...first,allMs:Math.round(performance.now()-start)}:first);
       }else if(performance.now()-start>15000)reject(Error('History never became visible'));
       else requestAnimationFrame(sample);
      }
      requestAnimationFrame(sample);
     });
    },host.sid,measureOnly));
    if(!measureOnly){
     await wait(100);
     const beforeIdle=await page.$$eval('#messages > .msg',nodes=>nodes.length);
     const batches=await page.evaluate(()=>{window.__historyIdle.batchSizes=[];window.__historyIdle.flush();return window.__historyIdle.batchSizes;});
     Object.assign(timings.at(-1),{beforeIdle,maxBatch:Math.max(0,...batches)});
     const reused=await page.$eval('#messages [data-msg-id="history-319"]',row=>{
      const same=row===window.__mountedTail;window.__mountedTail=row;return same;
     });
     if(opening==='reopen'){
      assert.ok(reused,'The already mounted latest reply survives re-entry');
      assert.equal(beforeIdle,rows.length,'Reopening the still-mounted chat keeps the full history');
     }else{
      assert.ok(beforeIdle<=16,opening+' keeps old messages out of the first frame and HTTP completion');
      assert.ok(batches.length>1 && Math.max(...batches)<=24,opening+' yields between bounded history batches');
     }
    }
    const ids=await page.$$eval('#messages > .msg',nodes=>nodes.map(node=>node.dataset.msgId));
    assert.deepEqual(ids,rows.map(row=>row.id),opening+' preserves the complete ordered history');
    timings.at(-1).opening=opening;
    if(opening!=='cached')await back();
    if(opening==='reopen'){
     await enter(host.other);await page.waitForSelector('#messages [data-msg-id="other-answer"]');await back();
    }
   }
   report.cases.push({scenario,timings});console.log(JSON.stringify({scenario,timings}));
   await context.close();continue;
  }
  await enter(host.sid);await page.waitForSelector('#messages [data-msg-id="history-41"]');await wait(100);
  assert.ok(await page.evaluate(()=>window.__historyIdle.jobs.size)>0,'A history paint callback is actually delayed');
  if(scenario==='append-before-idle')rows=[...rows,{id:'new-answer',role:'assistant',body:'更新的回复',ts:1700000001000}];
  if(scenario==='trim-before-idle')rows=rows.slice(-10);
  if(scenario==='replace-before-idle')rows=rows.map((row,i)=>i===0?{...row,body:'已修改的历史正文'}:
    i===rows.length-1?{...row,body:row.body.slice(0,71)+'Z'+row.body.slice(72)}:row);
  host.messages(rows);host.emitState();await wait(150);
  if(scenario==='leave-reenter'){await back();await enter(host.sid);await page.waitForSelector('#messages [data-msg-id="history-41"]');}
  if(scenario.startsWith('switch-')){
   await back();await enter(host.other);await page.waitForSelector('#messages [data-msg-id="other-answer"]');
   if(scenario==='switch-away-back'){await back();await enter(host.sid);await page.waitForSelector('#messages [data-msg-id="history-41"]');}
  }
  await wait(100);const flushed=await page.evaluate(()=>window.__historyIdle.flush());await wait(100);
  const actual=await page.$eval('#messages',box=>Array.from(box.querySelectorAll(':scope > .msg:not(.msg-pending)')).map(row=>({id:row.dataset.msgId,body:row.querySelector('.bubble').textContent.trim()})));
  const trace=await page.evaluate(()=>window.__historyIdle.trace);
  const expected=scenario==='switch-session'?[{id:'other-answer',body:'另一个会话'}]:rows;
  const result={scenario,expected:expected.length,actual:actual.length,unique:new Set(actual.map(row=>row.id)).size,flushed,duplicatesInTrace:trace.flatMap(row=>row.duplicateIds)};
  report.cases.push(result);fs.writeFileSync(path.join(out,scenario+'-trace.json'),JSON.stringify({trace,actual},null,2));
  assert.deepEqual(actual.map(row=>row.id),expected.map(row=>row.id),scenario+' keeps exactly the latest authoritative rows in order');
  for(let i=0;i<actual.length;i++)assert.equal(actual[i].body,expected[i].body,scenario+' keeps the latest body');
  assert.equal(result.unique,result.actual,scenario+' has no duplicate IDs');assert.deepEqual(result.duplicatesInTrace,[],scenario+' never paints a transient duplicate');
  console.log(JSON.stringify(result));await context.close();
 }
 assert.deepEqual(host.errors,[]);report.ok=true;
 console.log('PASS: cancelled idle history cannot duplicate, resurrect or overwrite messages, including session navigation.');
})().catch(async error=>{report.ok=false;report.error=error.stack;console.error(error.stack);process.exitCode=1;if(active&&!active.isClosed())await active.screenshot({path:path.join(out,'failure.png')}).catch(()=>{});}).finally(async()=>{
 host.releaseViews();host.releaseSends();host.releaseImages();if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();
 await new Promise(resolve=>host.server.close(resolve));fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'result.json'),JSON.stringify(report,null,2));
});
