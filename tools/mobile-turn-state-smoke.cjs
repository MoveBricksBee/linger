// Current-turn UI: settled content, concurrent liveness, terminal states and keyboard reveal.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),http=require('node:http');
const {pathToFileURL}=require('node:url'),cp=require('node:child_process'),spawn=cp.spawn;
cp.spawn=(command,args,options)=>spawn(command,args,{...options,windowsHide:true});require('node:module').syncBuiltinESMExports();
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const sid='mcp-701-9',streams=new Set(),errors=[],failedAssets=[],calls=[];
let engine='kiro',records=[],messages=[],waiting=false,revision=0,files,browser;
const tool=(id,status,label=id)=>({bubbleId:id,kind:'tool',label,status,detail:'任务内容 '+label,facet:{type:engine==='chatgpt'?'chatgpt':'term',activity:'command',command:'echo '+id},createdAt:new Date().toISOString()});
const snapshot=()=>({composerId:sid,order:records.map(s=>s.bubbleId),steps:records,totalSteps:records.length});
const frame=view=>{const session={id:sid,platform:engine,title:'卡片回归',workspace:'C:/fixture',messages,messageCount:messages.length,lastTs:Date.now()};
 const front=waiting?{requestId:'wait-1',sessionId:sid,expiresAt:Date.now()+60000,parked:false,index:0,pendingCount:1}:null;return{
 sessions:[session],viewSessionId:view,activeSession:view?session:null,bridgeConnected:true,chatgptPortUp:true,
 waitSnapshot:{front:view?front:null,activeSessionId:view,pendingWaits:front?[front]:[],sessionFronts:front?{[sid]:front}:{},sessionQueueCounts:front?{[sid]:1}:{},sessionRuntimeStatuses:waiting?{[sid]:{status:'waitingUser',since:1}}:{}},
 busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},composerLive:{},outbox:[],outboxCounts:{},ts:Date.now()};};
function emit(next,preserveRevision=false){const old=new Map(records.map(row=>[row.bubbleId,row.revision]));records=next.map((row,i)=>({...row,sequence:i,revision:preserveRevision&&old.has(row.bubbleId)?old.get(row.bubbleId):String(++revision)}));for(const res of streams)res.write('event: mirror\ndata: '+JSON.stringify(snapshot())+'\n\n');}
const server=http.createServer(async(req,res)=>{
 try{const url=new URL(req.url,'http://fixture'),route=url.pathname;let raw='';for await(const chunk of req)raw+=chunk;const q=raw?JSON.parse(raw):{};
 if(route.startsWith('/api/'))calls.push({route,q});
 const json=value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value));};
 if(route==='/api/connection')return json({ok:true,workspaceId:'turn-fixture',userId:'fixture-user',generation:1,capabilities:['workspace-guard-v1']});
 if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});streams.add(res);res.on('close',()=>streams.delete(res));return res.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');}
 if(route==='/api/state')return json(frame(url.searchParams.get('view')));
 if(route==='/api/view')return json({ok:true,frame:frame(q.sessionId)});
 if(route==='/api/session-model')return json({ok:true,engine,model:'fixture',models:[],params:[]});
 if(route==='/api/mirror/subscribe'||route==='/api/mirror/get')return json(snapshot());
 if(route==='/api/mirror/archive'){
  if(q.kind==='native')return json({steps:records.filter(s=>s.kind!=='user'),cursor:revision,totalSteps:records.filter(s=>s.kind!=='user').length,reset:true,sourceGeneration:engine});
  const step=records.find(s=>s.bubbleId===q.bubbleId),text=step?.detail||'';
  if(q.kind==='body')return json({text,nextOffset:Array.from(text).length,totalChars:Array.from(text).length,revision:step?.revision||'gone',done:true});
  if(q.bubbleId==='only-body')return json({body:{kind:'snippet',text:'按需展开的结果'}});
  return json({body:{kind:'none'}});
 }
 if(route.startsWith('/api/'))return json({ok:true,commands:[],clients:[],steps:[]});
 const file=files.get(route==='/'?'/index.html':route);if(!file){res.statusCode=404;return res.end();}
 res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':file.endsWith('.png')?'image/png':'text/html');res.end(fs.readFileSync(file));
 }catch(error){if(!res.destroyed){res.statusCode=500;res.end(JSON.stringify({error:error.message}));}}
});
(async()=>{
 const {phoneSourceFiles}=await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href);files=phoneSourceFiles();
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 for(engine of ['kiro','chatgpt']){
  waiting=false;messages=[{id:'question',role:'user',body:'检查项目',ts:Date.now()-1000}];emit(Array.from({length:30},(_,i)=>tool('done-'+i,'completed','已完成任务 '+i)));
  const page=await browser.newPage();page.setDefaultTimeout(10000);page.on('pageerror',e=>errors.push(e.message));
  page.on('response',r=>{if(r.status()>=400&&!new URL(r.url()).pathname.startsWith('/api/'))failedAssets.push(r.url());});
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(mode=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','turn-fixture'])+'.linger.mobile.clientEngine.v1',mode),engine);
  await page.goto('http://127.0.0.1:'+server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  await page.waitForSelector('.session-item[data-session-id="'+sid+'"]');await page.$eval('.session-item[data-session-id="'+sid+'"]',n=>n.click());
  await page.waitForSelector('#chat-screen:not([hidden])');
  await page.waitForFunction(()=>!document.getElementById('turn-live').hidden&&document.querySelector('#turn-live .turn-live-title')?.textContent.includes('30 步')).catch(async error=>{
    console.error({engine,errors,calls:calls.slice(-8),ui:await page.evaluate(()=>({body:document.body.textContent.slice(-800),turn:document.getElementById('turn-live').outerHTML}))});throw error;
  });
  assert.equal(await page.$$eval('#turn-live .turn-step',n=>n.length),1,'Collapsed snapshot keeps its retained last step for reopening');
  assert.equal(await page.$eval('#turn-live .turn-done-more',n=>n.textContent),'查看全部 30 步');
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'false','Opening a completed conversation starts with a folded process');
  assert.ok(await page.$eval('#turn-live',n=>{const height=n.getBoundingClientRect().height;return height>=44&&height<=96;}),'Completed conversation starts with a compact, operable summary');
  for(const width of [320,390,430]){
   await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
   assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
   if(process.argv[2]){const out=path.resolve(process.argv[2]);fs.mkdirSync(out,{recursive:true});await page.screenshot({path:path.join(out,engine+'-settled-'+width+'.png')});}
  }
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  await page.waitForFunction(()=>document.querySelectorAll('#turn-live .turn-step').length===30);
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'true');
  assert.ok(await page.$eval('#turn-live .turn-live-steps',n=>n.scrollHeight>n.clientHeight),'Expanded settled turn scrolls within its card');
  await page.keyboard.press('Enter');await page.waitForFunction(()=>document.querySelectorAll('#turn-live .turn-step').length===1);
  await page.$eval('#turn-live .turn-live-head',n=>n.click());await page.waitForFunction(()=>document.querySelectorAll('#turn-live .turn-step').length===30);
  await page.$eval('#turn-live .turn-live-head',n=>n.click());
  // A long turn with recovered command failures used to retain only the red
  // rows, hiding all successful work and even the final assistant result.
  const mixed=Array.from({length:78},(_,i)=>({
   ...tool('mixed-'+i,i<10?'error':'completed','命令 '+i),
   facet:{type:engine==='chatgpt'?'chatgpt':'term',activity:'command',command:'node task-'+i+'.cjs',exitCode:i<10?1:0,outputEmpty:false},
  }));
  emit([...mixed,{bubbleId:'mixed-result',kind:'text',status:'completed',detail:'修复完成，验证通过'}]);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-outcomes')?.textContent==='68 条命令完成 · 10 条命令未成功');
  assert.ok(await page.$('#turn-live [data-step-id="mixed-result"]'),'Final reply stays visible after earlier failures');
  assert.equal(await page.$$eval('#turn-live .turn-step-state--error',nodes=>nodes.length),0,'Historical failures do not monopolize the collapsed turn');
  await page.$eval('#turn-live .turn-live-head',n=>n.click());
  assert.equal(await page.$$eval('#turn-live .turn-step-state--error',nodes=>nodes.length),10,'All real failures remain in the expanded history');
  assert.equal(await page.$$eval('#turn-live .turn-step-state--completed',nodes=>nodes.length),68,'Successful commands keep their true outcomes');
  await page.$eval('#turn-live .turn-live-head',n=>n.click());
  if(process.argv[2])await page.screenshot({path:path.join(path.resolve(process.argv[2]),engine+'-mixed-outcomes.png')});
  const first=tool('first','loading','先启动的任务'),second=tool('second','loading','第二个任务'),last=tool('last','completed','最后完成的任务');
  emit([first,last]);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('正在执行 · 先启动的任务'));
  assert.ok(await page.$('#turn-live .activity-pulse.on'));
  assert.equal(await page.$eval('[data-step-id="first"] .turn-step-state',n=>n.textContent),'进行中');
  emit([first,second,last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('2 步进行中'));
  if(process.argv[2])await page.screenshot({path:path.join(path.resolve(process.argv[2]),engine+'-concurrent.png')});
  emit([first,{...second,status:'completed'},last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('先启动的任务'));
  emit([{...first,status:'completed'},{...second,status:'completed'},last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='执行过程 · 3 步');
  assert.equal(await page.$('#turn-live .activity-pulse.on'),null);
  emit([tool('bad','error','失败的任务'),second,last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('第二个任务'));
  assert.equal(await page.$eval('[data-step-id="bad"] .turn-step-state',n=>n.textContent),'失败');
  emit([tool('bad','error','失败的任务'),{...second,status:'cancelled'},last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='执行过程 · 3 步');
  assert.equal(await page.$('#turn-live .activity-pulse.on'),null);
  assert.equal(await page.$eval('[data-step-id="second"] .turn-step-state',n=>n.textContent),'已停止');
  const thinkA={bubbleId:'think-a',kind:'think',detail:'公开阶段 A',live:true},thinkB={bubbleId:'think-b',kind:'think',detail:'公开阶段 B',live:true};
  emit([thinkA,thinkB]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('2 步进行中'));
  emit([{...thinkA,live:false},thinkB],true);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='正在思考');
  assert.equal(await page.$('[data-step-id="think-a"].busy'),null,'A live-only transition updates the retained think row');
  emit([thinkA,{...thinkB,live:false}],true);
  await page.waitForFunction(()=>!!document.querySelector('[data-step-id="think-a"].busy')&&!document.querySelector('[data-step-id="think-b"].busy'));
  emit([{...thinkA,live:false},{...thinkB,live:false}],true);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='执行过程 · 2 步');
  for(const settled of [{live:false},{live:undefined,durationMs:0}]){
   const active={live:undefined,durationMs:undefined};
   emit([{...thinkA,...active},{...thinkB,...settled}]);
   await page.waitForFunction(()=>!!document.querySelector('[data-step-id="think-a"].busy')&&!document.querySelector('[data-step-id="think-b"].busy'));
   emit([{...thinkA,...settled},{...thinkB,...active}],true);
   await page.waitForFunction(()=>!document.querySelector('[data-step-id="think-a"].busy')&&!!document.querySelector('[data-step-id="think-b"].busy'));
  }
  for(const [step,label] of [
   [{kind:'think',status:'completed',live:true},'思考完成'],[{kind:'think',durationMs:0},'思考 · 0s'],
   [{kind:'think',status:'cancelled'},'思考已停止'],[{kind:'think',status:'error'},'思考中断'],
  ]){
   emit([{bubbleId:'think',detail:'已发布的阶段摘要',...step}]);
   await page.waitForFunction(value=>document.querySelector('#turn-live .turn-step-kind').textContent===value,{},label);
   assert.equal(await page.$('#turn-live .activity-pulse.on'),null,'A terminal think without duration cannot remain running');
  }
  const reply={bubbleId:'reply',kind:'text',label:'回复',detail:'公开的回复正文',status:'loading',live:true};
  emit([reply,last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='正在回复');
  emit([{...reply,status:'completed'},last]);await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent==='执行过程 · 2 步');
  assert.equal(await page.$('#turn-live .activity-pulse.on'),null,'Terminal state overrides a stale live bit');
  assert.ok(await page.$eval('#turn-live',n=>n.textContent.includes('公开的回复正文')));
  emit([{bubbleId:'old-user',kind:'user'},tool('old','completed','上一回合'),{bubbleId:'new-user',kind:'user'},first]);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('先启动的任务'));
  assert.ok(!await page.$eval('#turn-live',n=>n.textContent.includes('上一回合')));
  emit([{bubbleId:'only-body',kind:'tool',label:'只有展开体',status:'completed'}]);
  await page.waitForSelector('#turn-live [data-step-id="only-body"]');
  assert.equal(await page.$('#turn-live [data-step-id="only-body"] summary'),null);
  emit([{bubbleId:'only-body',kind:'tool',label:'只有展开体',status:'completed',expandable:true}],true);
  await page.waitForSelector('#turn-live [data-step-id="only-body"] summary');
  if(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded'))!=='true')await page.$eval('#turn-live .turn-live-head',n=>n.click());
  await page.$eval('#turn-live [data-step-id="only-body"] summary',n=>n.click());
  await page.waitForFunction(()=>document.getElementById('turn-live').textContent.includes('按需展开的结果'));
  // Select visible text after the disclosure has finished exposing its body.
  await page.waitForFunction(()=>!document.getElementById('turn-live').getAnimations().some(animation=>animation.playState==='running'));
  const selectedLog=await page.$eval('#turn-live [data-step-id="only-body"]',node=>{
   const walker=document.createTreeWalker(node,NodeFilter.SHOW_TEXT),needle='按需展开的结果';let text;
   while((text=walker.nextNode()))if(text.nodeValue.includes(needle))break;
   if(!text)throw Error('Expanded log has no selectable result text');
   const start=text.nodeValue.indexOf(needle),range=document.createRange(),selection=getSelection();
   range.setStart(text,start);range.setEnd(text,start+needle.length);selection.removeAllRanges();selection.addRange(range);return selection.toString();
  });
  emit(records);await new Promise(resolve=>setTimeout(resolve,120));
  assert.equal(await page.evaluate(()=>getSelection().toString()),selectedLog,'A same-content log revision preserves text selected for copying');
  await page.evaluate(()=>getSelection().removeAllRanges());
  // A user may be reading expanded process details when the authoritative
  // waiting state arrives before the mirror's final command frame.
  const completionRows=[tool('finish-live','loading','正在收尾'),last,{bubbleId:'only-body',kind:'tool',label:'只有展开体',status:'completed',expandable:true}];
  emit(completionRows);
  await page.waitForFunction(()=>document.querySelector('#turn-live .turn-live-title').textContent.includes('正在收尾'));
  if(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded'))!=='true')await page.$eval('#turn-live .turn-live-head',n=>n.click());
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'true','Running process details remain available to expand');
  waiting=true;for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await page.waitForFunction(()=>!document.getElementById('turn-live').hidden&&document.getElementById('turn-live').classList.contains('settled'));
  assert.ok(await page.$('#messages > #turn-live'),'Completed process remains in its chat turn');
  assert.equal(await page.$('#turn-live .activity-pulse.on'),null,'Waiting state ends the running indicator');
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'false','Waiting transition folds even manually expanded process details');
  const collapsed=await page.$eval('#turn-live',n=>{
   const body=n.querySelector('.turn-live-steps'),panel=n.getBoundingClientRect(),rect=body?.getBoundingClientRect(),style=body&&getComputedStyle(body);
   return {height:panel.height,detailsVisible:!!(rect&&!body.hidden&&style.display!=='none'&&style.visibility!=='hidden'&&Math.min(rect.bottom,panel.bottom)>Math.max(rect.top,panel.top)+2)};
  });
  assert.ok(collapsed.height>=44&&collapsed.height<=96,'Completed process keeps a compact summary');
  assert.equal(collapsed.detailsVisible,false,'Completed process body is hidden');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'true','Completed process can be manually reopened');
  const completedRows=completionRows.map(row=>({...row,status:'completed'}));
  emit(completedRows);for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await new Promise(resolve=>setTimeout(resolve,120));
  emit(completedRows,true);for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await new Promise(resolve=>setTimeout(resolve,120));
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'true','Late and repeated terminal frames preserve manual reopening');
  assert.ok(await page.$eval('#turn-live .turn-live-steps',n=>n.getBoundingClientRect().height>30),'Reopened completed details stay readable');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'false');
  // A final transcript can outlive the runtime row. A late loading mirror row
  // must not turn that completed reply back into active execution.
  messages.push({id:'runtime-free-answer',role:'assistant',body:'该回合正式回复已经完成。',ts:Date.now()});waiting=false;
  for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await page.waitForSelector('#messages [data-msg-id="runtime-free-answer"]');
  emit([...completedRows,tool('late-loading','loading','迟到的执行记录')]);
  for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await new Promise(resolve=>setTimeout(resolve,120));
  assert.equal(await page.$eval('#turn-live',n=>n.classList.contains('settled')&&n.classList.contains('collapsed')),true,'The final reply locks completion even when the runtime entry has disappeared');
  assert.equal(await page.$('#turn-live .activity-pulse.on'),null,'Late loading records cannot restart a completed reply');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  emit(records,true);for(const res of streams)res.write('event: state\ndata: '+JSON.stringify(frame(sid))+'\n\n');
  await new Promise(resolve=>setTimeout(resolve,120));
  assert.equal(await page.$eval('#turn-live .turn-live-head',n=>n.getAttribute('aria-expanded')),'true','Completion lock still permits manually reopening synchronized late records');
  await page.close();console.log(engine+': settled content/reveal/compact layout, parallel completion order, terminal think/text, failure/cancel, keyboard, completion folding and manual reopening passed');
 }
 assert.deepEqual(errors,[]);assert.deepEqual(failedAssets,[]);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 if(browser)await browser.close();for(const res of streams)res.end();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));
});
