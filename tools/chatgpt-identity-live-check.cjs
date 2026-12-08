// Read-only live proof of one thread row, retained original messages and phone listing.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const [thread,kept,baseline]=process.argv.slice(2);assert.ok(thread&&kept&&baseline);
const root=path.join(process.env.APPDATA,'com.linger.app');
const prior=JSON.parse(fs.readFileSync(baseline,'utf8')).sessions.find(s=>s.id===kept);assert.ok(prior);
(async()=>{
 let rows;const deadline=Date.now()+90000;
 for(;;){rows=JSON.parse(fs.readFileSync(path.join(root,'sessions.json'),'utf8')).sessions.filter(s=>s.chatgptThreadId===thread||s.pageThreadId===thread);if(rows.length===1)break;if(Date.now()>deadline)throw Error('Thread still has '+rows.length+' rows');await new Promise(r=>setTimeout(r,1000));}
 const row=rows[0];assert.equal(row.id,kept);assert.equal(row.preferredModel,prior.preferredModel);
 for(const message of prior.messages)assert.ok(row.messages.some(m=>m.id===message.id&&m.body===message.body),'Original message retained');
 const aliases=row.chatgptSessionAliases||[];
 console.log(JSON.stringify({threadRows:rows.length,originalMessagesRetained:prior.messages.length,messages:row.messages.length,preferredModelRetained:true,aliases:aliases.length}));
 const settings=JSON.parse(fs.readFileSync(path.join(root,'settings.json'),'utf8'));
 const origin='http://127.0.0.1:'+settings.mobileSyncPort,auth=encodeURIComponent(settings.mobileSyncToken);
 const readyDeadline=Date.now()+90000;
 for(;;){try{const r=await fetch(origin+'/api/state?k='+auth,{signal:AbortSignal.timeout(2000)});if(r.ok)break;}catch{}if(Date.now()>readyDeadline)throw Error('Mobile service did not become ready');await new Promise(r=>setTimeout(r,1000));}
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewport({width:390,height:844,isMobile:true});
  await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
  await page.goto(origin+'/#k='+auth,{waitUntil:'domcontentloaded'});
  await page.waitForFunction(id=>Array.from(document.querySelectorAll('.session-item')).some(n=>n.dataset.sessionId===id),{timeout:30000},kept);
  const count=await page.$$eval('.session-item',(nodes,ids)=>nodes.filter(n=>ids.includes(n.dataset.sessionId)).length,[kept,...aliases]);
  assert.equal(count,1);assert.deepEqual(errors,[]);
  console.log(JSON.stringify({phoneVisibleEntries:count,pageErrors:errors.length,modelPromptsSent:0}));
 }finally{await browser.close();}
})().catch(e=>{console.error(e.message.replace(/([?&#]k=)[^&#\s]+/g,'$1[redacted]'));process.exitCode=1});
