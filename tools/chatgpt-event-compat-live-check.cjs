// Read-only native IPC/source comparison. Never sends a model prompt or emulates the WebView.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const sessions=JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/sessions.json'),'utf8')).sessions;
const root=process.env.CODEX_HOME||path.join(process.env.USERPROFILE,'.codex');
const summary=item=>[({started:'已启动子代理',interacted:'已与子代理交互',completed:'子代理已完成',interrupted:'子代理已中断'})[item.kind]||'子代理活动',
  ...['agent_path','model','reasoning_effort'].map(key=>item[key]).filter(value=>typeof value==='string'&&value)].join(' · ');
const fullBody=(page,query)=>page.evaluate(async q=>{
 let text='',offset=0,revision='';
 for(;;){
  const part=await __TAURI_INTERNALS__.invoke('mirror_archive',{...q,offset,revision});
  text+=part.text;if(part.done)return text;
  if(part.nextOffset<=offset)throw Error('Body cursor did not advance');
  offset=part.nextOffset;revision=part.revision;
 }
},query);
(async()=>{
 const ids=process.argv.slice(2);assert.ok(ids.length,'Pass bound sessions containing native activity events');
 const bridgePort=Number(fs.readFileSync(path.join(process.env.USERPROFILE,'.cursor/linger-bridge.port'),'utf8').trim());
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
 try{
  let page;
  for(const candidate of await browser.pages()){
   if(!/^https?:\/\/tauri\.localhost\/(?:index.html)?$/.test(candidate.url()))continue;
   const port=await candidate.evaluate(async()=>(await window.__TAURI_INTERNALS__.invoke('get_state')).bridgePort).catch(()=>null);
   if(port===bridgePort){page=candidate;break;}
  }
  assert.ok(page,'Select the intended native backend by bridgePort');
  await page.waitForFunction(()=>!!window.__TAURI_INTERNALS__&&!!window.lingerChatgptMirror,{timeout:20000});
  for(const asset of ['AppShell-BD2qs8dX.js','linger-chatgpt-mirror.js','linger-panel.css']){
   const shipped=await page.evaluate(asset=>fetch('/assets/'+asset).then(r=>r.text()),asset);
   const hash=value=>crypto.createHash('sha256').update(value).digest('hex');
   assert.equal(hash(shipped),hash(fs.readFileSync(path.join(__dirname,'../frontend/assets',asset))),'Shipped '+asset+' matches the source');
  }
  for(const id of ids){
   const session=sessions.find(s=>s.id===id),thread=session?.chatgptThreadId||session?.extra?.chatgptThreadId;assert.ok(thread);
   const files=['sessions','archived_sessions'].flatMap(dir=>{
    const base=path.join(root,dir);return fs.existsSync(base)?fs.readdirSync(base,{recursive:true}).filter(p=>p.endsWith(thread+'.jsonl')).map(p=>path.join(base,p)):[];
   });assert.equal(files.length,1);
   const agents=new Map(),collab=new Map(),plans=new Map();let contexts=0;
   for(const line of fs.readFileSync(files[0],'utf8').split('\n')){
    let r;try{r=JSON.parse(line)}catch{continue}
    const item=r.type==='event_msg'&&r.payload?.item;
    if(item?.type==='SubAgentActivity')agents.set('codex-item-'+item.id,item);
    if(item?.type==='CollabAgentToolCall')collab.set('codex-item-'+item.id,item);
    if(item?.type==='Plan')plans.set('codex-item-'+item.id,item);
    if(item?.type==='ContextCompaction')contexts++;
   }
   const native=await page.evaluate(composerId=>__TAURI_INTERNALS__.invoke('mirror_archive',{composerId,kind:'native',since:0}),id);
   assert.equal(native.warning,'','Known client events do not trigger sync warnings');
   for(const [bubbleId,item] of agents){
    const step=native.steps.find(s=>s.bubbleId===bubbleId);assert.ok(step,'Activity is present in the main feed');
    assert.equal(step.facet.activity,'subagent');
    assert.equal(step.facet.command,summary(item));
    const body=await page.evaluate(q=>__TAURI_INTERNALS__.invoke('mirror_archive',q),{composerId:id,kind:'body',bubbleId,offset:0});
    assert.equal(body.text,summary(item));assert.equal(body.done,true);
   }
   for(const [bubbleId,item] of collab){
    const step=native.steps.find(s=>s.bubbleId===bubbleId);assert.ok(step,'Collaboration call is present in the main feed');
    assert.equal(step.facet.activity,'subagent');
    if(item.status==='completed')assert.equal(step.status,'completed','A completed wait does not leave a running step');
    if(item.status==='failed')assert.equal(step.status,'error');
    if(item.tool==='wait')assert.match(step.facet.command,/等待子代理/);
    const body=await fullBody(page,{composerId:id,kind:'body',bubbleId});
    assert.ok(body.includes('工具：'+item.tool),'Expanded body identifies the native tool');
    if(item.prompt)assert.ok(body.includes(item.prompt),'Complete public prompt survives pagination');
   }
   for(const [bubbleId,item] of plans){
    const step=native.steps.find(s=>s.bubbleId===bubbleId);assert.ok(step,'Published plan is present in the main feed');
    assert.equal(step.kind,'text');assert.equal(step.live,false);assert.equal(step.facet.phase,'plan');
    assert.equal(await fullBody(page,{composerId:id,kind:'body',bubbleId}),item.text,'Plan Markdown is complete');
   }
   console.log(JSON.stringify({session:id,subagentEvents:agents.size,collabToolEvents:collab.size,planEvents:plans.size,contextEvents:contexts,warning:native.warning,promptsSent:0}));
  }
 }finally{browser.disconnect();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
