// Real phone resources; isolated SSE snapshots include already-terminal chunks.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const host=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>'))+`
 return {server,streams,errors,sid,other,message,tool,emitState,emitMirror,releaseViews,releaseSends,releaseImages,
 configure(map){files=map;},setMessages(rows){messages=rows;},runtime(value){runtime=value;},get messages(){return messages;}};
`)(require,__dirname);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const out=path.resolve(process.env.LINGER_MOBILE_TURN_DOCK_OUT||path.join(__dirname,'../output/mobile-turn-dock-20261116')),wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let browser;const results=[];
(async()=>{
 fs.mkdirSync(out,{recursive:true});host.configure((await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles());
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 for(const width of process.argv.includes('--one')?[390]:[320,390,430]){
  host.runtime('waitingUser');host.setMessages([...Array.from({length:32},(_,i)=>host.message('h'+i,i%2?'assistant':'user',('历史消息'+i+'。\n\n').repeat(3))),host.message('question','user','执行检查并持续显示进度')]);host.emitMirror([]);
  const page=await browser.newPage();page.setDefaultTimeout(12000);page.on('pageerror',error=>{if(!host.errors.length)console.error(error.stack);host.errors.push(error.message);});
  await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(width=>{
   localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt');
   localStorage.setItem('linger.mobile.theme.v1',width===390?'light':'dark');
  },width);
  const tap=selector=>page.$eval(selector,node=>node.click());
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('#messages [data-msg-id="question"]');await wait(180);
  host.runtime('replying');host.emitState();await wait(50);
  const text='已经收到的真实执行说明，分段平滑追加，不凭空补内容。'.repeat(22)+' 👨‍👩‍👧‍👦 e\u0301';
  const row={bubbleId:'terminal-chunk',kind:'text',status:'completed',live:false,detail:text};
  await page.evaluate(()=>{window.__prefixes=[];const sample=()=>{window.__prefixes.push((document.querySelector('#turn-live [data-step-id="terminal-chunk"] .turn-step-detail')?.textContent||'').trimEnd());window.__sampling=requestAnimationFrame(sample);};sample();});
  host.emitMirror([row]);await page.waitForSelector('#turn-live [data-step-id="terminal-chunk"]');
  await wait(220);await page.screenshot({path:path.join(out,width+'-typing.png')});
  await page.waitForFunction(text=>document.querySelector('#turn-live [data-step-id="terminal-chunk"] .turn-step-detail')?.textContent.trim()===text,{},text);
  const prefixes=await page.evaluate(()=>{cancelAnimationFrame(window.__sampling);return window.__prefixes;});
  assert.ok(new Set(prefixes.filter(Boolean)).size>=6,'A completed snapshot arriving during execution is visibly typed, not dumped as one block');
  assert.ok(prefixes.every(value=>text.startsWith(value)),'Only real received prefixes appear');
  const dock=await page.$eval('#turn-live',node=>{const rect=node.getBoundingClientRect(),parent=node.parentElement.getBoundingClientRect(),messages=document.getElementById('messages').getBoundingClientRect();return {parent:node.parentElement.id,bottomGap:parent.bottom-rect.bottom,overlap:messages.bottom-rect.top,height:rect.height};});
  assert.equal(dock.parent,'turn-dock','Running execution stays outside the history scroller, above the bottom controls');
  assert.ok(dock.bottomGap>=0&&dock.bottomGap<=10&&dock.overlap<=1,'The output dock stays against the bottom controls without covering history');
  const body=()=>page.$eval('#turn-live .turn-live-steps',node=>({top:node.scrollTop,max:node.scrollHeight-node.clientHeight,height:node.clientHeight}));
  await wait(350);let pos=await body();assert.ok(Math.abs(pos.max-pos.top)<2,'Latest execution follows the bottom');
  // Manual history reading remains independent of live output in the dock.
  await page.$eval('#messages',box=>{box.dispatchEvent(new WheelEvent('wheel',{deltaY:-500,bubbles:true}));box.scrollTop=350;});await wait(50);
  const anchor=await page.$eval('#messages',box=>{const edge=box.getBoundingClientRect().top,row=[...box.children].find(row=>row.classList.contains('msg')&&row.getBoundingClientRect().bottom>edge);return {id:row.dataset.msgId,y:row.getBoundingClientRect().top};});
  const toolText='检查结果逐行持续写入。\n'.repeat(42),tool={bubbleId:'terminal-tool',kind:'tool',label:'检查工具',status:'completed',detail:toolText};
  host.emitMirror([row,tool]);await page.waitForSelector('#turn-live [data-step-id="terminal-tool"]');await wait(180);
  assert.ok(await page.$('#turn-live [data-step-id="terminal-tool"] .is-typing'),'New tool output also uses the reveal path');
  await page.waitForFunction(()=>!document.querySelector('#turn-live .is-typing'));await wait(350);
  const drift=await page.$eval('#messages',(box,anchor)=>[...box.children].find(row=>row.dataset.msgId===anchor.id).getBoundingClientRect().top-anchor.y,anchor);
  assert.ok(Math.abs(drift)<2,'Execution typing does not move the main history anchor');
  pos=await body();assert.ok(Math.abs(pos.max-pos.top)<2,'Appending another step keeps the dock at the newest output');
  // Upward intent pauses just this process scroller, and survives fresh rows.
  await page.$eval('#turn-live .turn-live-steps',node=>{node.dispatchEvent(new WheelEvent('wheel',{deltaY:-200,bubbles:true}));node.scrollTop=70;});await wait(80);
  const paused=await body(),next={...tool,bubbleId:'next-tool',detail:'下一项工具输出\n'.repeat(35)};host.emitMirror([row,tool,next]);await wait(1400);
  pos=await body();assert.ok(Math.abs(pos.top-paused.top)<2,'Reading older execution is not dragged back to the bottom');
  await page.waitForSelector('#turn-latest:not([hidden])');await tap('#turn-latest');await wait(650);
  pos=await body();assert.ok(Math.abs(pos.max-pos.top)<2,'Jump to latest resumes following');
  assert.equal(await page.$eval('#turn-latest',node=>node.hidden),true);
  const heading=await page.$eval('#turn-live',node=>{const p=node.getBoundingClientRect(),h=node.querySelector('.turn-live-head').getBoundingClientRect();return {panelTop:p.top,headTop:h.top,headBottom:h.bottom,panelBottom:p.bottom,outerScroll:node.scrollTop};});
  assert.ok(heading.headTop>=heading.panelTop&&heading.headBottom<=heading.panelBottom,'Following output never scrolls its fixed heading out of the dock: '+JSON.stringify(heading));
  await page.screenshot({path:path.join(out,width+'-following.png')});
  // Terminal synchronization completes immediately and returns a compact
  // process summary to its original question, leaving the answer prominent.
  host.messages.push(host.message('answer','assistant','检查完成，正式回复单独展示。'));host.runtime('waitingUser');host.emitState();
  await page.waitForSelector('#messages [data-msg-id="answer"]').catch(async error=>{
   console.error(JSON.stringify(await page.evaluate(()=>({ids:[...document.querySelectorAll('#messages .msg')].map(n=>n.dataset.msgId),hidden:document.getElementById('chat-screen').hidden,turnParent:document.getElementById('turn-live').parentElement.id,waiting:document.getElementById('wait-bar').hidden,stoppable:!document.getElementById('stop-btn')?.hidden,context:window.lingerAutonomousContext?.()}))));throw error;
  });await wait(180);
  assert.equal(await page.$eval('#turn-dock',node=>node.hidden),true);
  assert.equal(await page.$eval('#turn-live',node=>node.parentElement.id==='messages'&&node.classList.contains('collapsed')),true);
  assert.equal(await page.$eval('#turn-live',node=>node.nextElementSibling?.dataset.msgId),'answer');
  await page.screenshot({path:path.join(out,width+'-completed.png')});
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true');
  host.emitState();host.emitMirror([row,tool,next]);await wait(120);assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true');
  await page.screenshot({path:path.join(out,width+'-reopened.png')});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
  results.push({width,distinctPrefixes:new Set(prefixes.filter(Boolean)).size,dock,historyDrift:drift,pausedTop:paused.top});await page.close();console.log('PASS: '+width+'px docked terminal/text/tool typing, independent scroll, pause/resume, completion');
 }
 assert.deepEqual(host.errors,[]);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 host.releaseViews();host.releaseSends();host.releaseImages();if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();await new Promise(resolve=>host.server.close(resolve));
 fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({ok:!process.exitCode,results,errors:host.errors},null,2));
});
