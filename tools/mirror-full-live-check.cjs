// Read-only real PC/phone verification against exact bound rollout records.
// Prints only counts, body lengths and hashes. Never sends model prompts.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const data=path.join(process.env.APPDATA,'com.linger.app');
const settings=JSON.parse(fs.readFileSync(path.join(data,'settings.json'),'utf8'));
const sessions=JSON.parse(fs.readFileSync(path.join(data,'sessions.json'),'utf8')).sessions;
const origin='http://127.0.0.1:'+settings.mobileSyncPort, auth=encodeURIComponent(settings.mobileSyncToken);
const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
const wait=name=>/^(sleep|wait_for_user_input)$/.test(name.split(/[.:]/).at(-1))||name.endsWith('__wait_for_user_input');
function onlyWait(script){
 let found=false;
 for(const m of script.matchAll(/tools/g)){
  if(/[A-Za-z0-9_$]/.test(script[m.index-1]||'')||/[A-Za-z0-9_$]/.test(script[m.index+5]||''))continue;
  const call=script.slice(m.index+5).match(/^\s*\.\s*([A-Za-z0-9_]*)\s*\(/);
  if(!call||!wait(call[1]))return false;found=true;
 }return found;
}
function source(id){
 const session=sessions.find(s=>s.id===id),thread=session?.chatgptThreadId||session?.extra?.chatgptThreadId;
 assert.ok(thread,'Session is bound to an exact thread');
 const files=['sessions','archived_sessions'].flatMap(dir=>{
  const base=path.join(root,dir);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true}).filter(p=>p.endsWith(thread+'.jsonl')).map(p=>path.join(base,p)):[];
 });assert.equal(files.length,1);
 const ids=new Set(),samples=new Map();
 for(const line of fs.readFileSync(files[0],'utf8').split('\n')){
  let r;try{r=JSON.parse(line)}catch{continue}const p=r.payload||{},i=p.item||{};
  if(r.type==='response_item'&&['function_call','custom_tool_call'].includes(p.type)&&p.call_id&&!wait(p.name||'')&&!(p.name==='exec'&&onlyWait(p.input||p.arguments||'')))ids.add('codex-call-'+p.call_id);
  if(r.type!=='event_msg'||!['item_completed','item_started'].includes(p.type)||!i.id)continue;
  let visible=['AgentMessage','CommandExecution','FileChange','ImageView','Reasoning','ContextCompaction'].includes(i.type)
   ||i.type==='McpToolCall'&&!wait(i.tool||'')||i.type==='Extension'&&i.kind&&!wait(i.kind);
  if(i.type==='AgentMessage')visible=typeof i.content==='string'?!!i.content:Array.isArray(i.content)&&i.content.some(b=>['Text','text','input_text','output_text'].includes(b.type)&&b.text);
  if(visible)ids.add('codex-item-'+i.id);
  if(i.type==='CommandExecution'){
   if((i.aggregated_output||'').length>32000||samples.has(i.id)){
    const command=typeof i.command==='string'?i.command:Array.isArray(i.command)&&i.command.length?i.command.join(' '):(i.parsed_cmd||[]).map(r=>r.cmd||'').join('\n');
    samples.set(i.id,{id:'codex-item-'+i.id,text:command+'\n\n'+(i.aggregated_output||'')+(Number.isInteger(i.exit_code)?'\n\n退出码：'+i.exit_code:'')});
   }
  }
 }
 const sample=[...samples.values()].filter(s=>s.text.length>32000).sort((a,b)=>a.text.length-b.text.length)[0];
 return {ids,sample,bytes:fs.statSync(files[0]).size};
}
async function verify(page,id,expected,mode){
 if(mode==='phone'){
  await page.waitForFunction(ids=>{
   for(const head of document.querySelectorAll('.turn-live:not([hidden]) .turn-live-head[aria-expanded="false"]:not(:disabled)'))head.click();
   const actual=new Set([...document.querySelectorAll('#chat-screen .turn-step')].map(row=>row.dataset.stepId));
   return ids.every(id=>actual.has(id));
  },{timeout:30000},[...expected.ids]);
  const actual=await page.$$eval('#chat-screen .turn-step',rows=>rows.map(row=>row.dataset.stepId));
  assert.equal(new Set(actual).size,actual.length,'No duplicate execution rows in chat');
  let bodyProof=null;
  if(expected.sample){
   const sample=expected.sample,selector='[data-step-id="'+sample.id+'"]';
   await page.$eval(selector,row=>{for(const details of row.querySelectorAll('details'))details.open=true;});
   await page.waitForFunction(({selector,text})=>document.querySelector(selector+' .turn-step-detail')?.textContent.includes(text),{timeout:30000},{selector,text:sample.text});
   bodyProof={characters:Array.from(sample.text).length,sha256:crypto.createHash('sha256').update(sample.text).digest('hex')};
  }
  assert.equal(await page.$('#mirror-btn, #mirror-sheet'),null);
  return{mode,session:id,sourceRecords:expected.ids.size,renderedRecords:actual.length,rolloutBytes:expected.bytes,fullBody:bodyProof};
 }
 await page.waitForSelector('.linger-archive[open]',{timeout:30000});
 await page.waitForFunction(id=>document.querySelector('.linger-archive[open]')?.dataset.composerId===id,{timeout:30000},id);
 const errors=[];page.on('pageerror',e=>errors.push(e.message));
 await page.$eval('.archive-live',el=>{if(el.checked)el.click()});
 await page.waitForFunction(()=>document.querySelectorAll('.archive-list details').length>0,{timeout:30000});
 for(let n=0;n<10000;n++){
  if(await page.$eval('.archive-older',el=>el.hidden))break;
  const before=await page.$$eval('.archive-list details',rows=>rows.length);
  await page.$eval('.archive-older',el=>el.click());
  await page.waitForFunction(n=>document.querySelectorAll('.archive-list details').length>n||document.querySelector('.archive-older').hidden,{timeout:30000},before);
 }
 const actual=await page.$$eval('.archive-list details',rows=>rows.map(row=>row.dataset.stepId));
 assert.equal(new Set(actual).size,actual.length,'No duplicate execution rows');
 for(const key of expected.ids)assert.ok(actual.includes(key),'Missing source record '+key);
 let bodyProof=null;
 if(expected.sample){
  const sample=expected.sample;
  await page.$$eval('.archive-list details',(rows,id)=>{const row=rows.find(r=>r.dataset.stepId===id);if(!row)throw Error('Missing long output row');row.open=true},sample.id);
  const selector='[data-step-id="'+sample.id+'"]';
  await page.waitForFunction(sel=>document.querySelector(sel+' pre')?.textContent.length>0,{timeout:30000},selector);
  for(let n=0;n<10000;n++){
   if(await page.$eval(selector+' .archive-body-more',el=>el.hidden))break;
   const before=await page.$eval(selector+' pre',el=>el.textContent.length);
   await page.$eval(selector+' .archive-body-more',el=>el.click());
   await page.waitForFunction(({sel,before})=>document.querySelector(sel+' pre').textContent.length>before,{timeout:30000},{sel:selector,before});
  }
  const text=await page.$eval(selector+' pre',el=>el.textContent);
  assert.equal(text,sample.text,'Full output must match source through its final character');
  bodyProof={characters:Array.from(text).length,sha256:crypto.createHash('sha256').update(text).digest('hex')};
 }
 assert.deepEqual(errors,[]);
 await page.$$eval('.linger-archive header button',buttons=>buttons.at(-1).click());
 await page.waitForFunction(()=>!document.querySelector('.linger-archive'),{timeout:30000});
 return {mode,session:id,sourceRecords:expected.ids.size,renderedRecords:actual.length,rolloutBytes:expected.bytes,fullBody:bodyProof,pageErrors:errors.length};
}
(async()=>{
 const pc=process.argv.includes('--pc');const ids=process.argv.slice(2).filter(a=>a!=='--pc');assert.ok(ids.length);
 const deadline=Date.now()+120000;
 for(;;){try{const r=await fetch(origin+'/api/state?k='+auth,{signal:AbortSignal.timeout(2000)});if(r.ok)break}catch{}if(Date.now()>deadline)throw Error('Mobile service did not become ready');await new Promise(r=>setTimeout(r,1000));}
 const results=[];
 if(pc){
  const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9465',defaultViewport:null});
  try{
   const pages=await browser.pages();let page;
   for(const p of pages){if(await p.evaluate(()=>!!window.lingerMirrorArchive&&!!window.__TAURI_INTERNALS__).catch(()=>false)){page=p;break}}
   assert.ok(page,'Real PC viewer and native IPC are loaded');
   for(const id of ids){const expected=source(id);await page.evaluate(id=>window.lingerMirrorArchive.open(id,q=>window.__TAURI_INTERNALS__.invoke('mirror_archive',q)),id);const result=await verify(page,id,expected,'pc-native');results.push(result);console.log(JSON.stringify({verified:result}));}
  }finally{browser.disconnect();}
 }
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  const page=await browser.newPage();await page.setViewport({width:390,height:844,isMobile:true});
  await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
  const sends=[];page.on('request',r=>{if(r.method()==='POST'&&['/api/reply','/api/chatgpt/create'].includes(new URL(r.url()).pathname))sends.push('send')});
  await page.goto(origin+'/#k='+auth,{waitUntil:'domcontentloaded'});
  for(const id of ids){
   const expected=source(id);
   await page.waitForFunction(id=>Array.from(document.querySelectorAll('.session-item')).some(r=>r.dataset.sessionId===id),{},id);
   await page.$$eval('.session-item',(rows,id)=>rows.find(r=>r.dataset.sessionId===id).click(),id);
   await page.waitForSelector('#chat-screen:not([hidden])');
   const result=await verify(page,id,expected,'phone');results.push(result);console.log(JSON.stringify({verified:result}));
   await page.$eval('#back-btn',el=>el.click());
  }
  assert.deepEqual(sends,[]);
 }finally{await browser.close();}
 console.log(JSON.stringify({ok:true,results,modelPromptsSent:0}));
})().catch(e=>{console.error((e.stack||e.message).replace(/([?&#]k=)[^&#\s]+/g,'$1[redacted]'));process.exitCode=1});
