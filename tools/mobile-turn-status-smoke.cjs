// Unified reply/execution header. Isolated phone HTTP/SSE; no native WebView or model calls.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const host=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>'))+`
 let engine='chatgpt',attention='';
 const originalState=state;
 state=(...args)=>{const value=originalState(...args);value.sessions.forEach(session=>{session.platform=engine;if(session.id===sid)session.sessionAutonomyAttention=attention;});
  value.waitSnapshot.sessionRuntimeStatuses[sid].since=Date.now()-125000;
  if(engine==='cursor'){const active=!!value.viewSessionId,session={...value.sessions[0],id:'unmapped-session'};
   value.sessions=[session];value.viewSessionId=active?session.id:null;value.activeSession=active?session:null;
   value.waitSnapshot.sessionRuntimeStatuses={[session.id]:{status:runtime,since:Date.now()-125000}};}
  return value;};
 return {server,streams,errors,sid,other,message,tool,emitState,emitMirror,releaseViews,releaseSends,releaseImages,
 configure(map){files=map;},setMessages(rows){messages=rows;},setAttention(value){attention=value;},runtime(value){runtime=value;},engine(value){engine=value;},get messages(){return messages;}};
`)(require,__dirname);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const out=path.resolve(process.env.LINGER_MOBILE_TURN_STATUS_OUT||path.join(__dirname,'../output/mobile-turn-status-20261117')),wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let browser,transportDown=false,subscribeFails=false;
const stopRequests=[],heldStops=[],results=[];
const record=label=>{results.push(label);console.log('PASS: '+label);};
(async()=>{
 fs.mkdirSync(out,{recursive:true});host.configure((await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles());
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 const page=await browser.newPage();page.setDefaultTimeout(10000);page.on('pageerror',error=>host.errors.push(error.message));
 const handleRequest = request=>{
  const route=new URL(request.url()).pathname;
  if(route==='/api/stop'){stopRequests.push(JSON.parse(request.postData()));heldStops.push(request);return;}
  if(transportDown&&['/api/state','/api/events'].includes(route))return request.respond({status:503,contentType:'application/json',body:'{"error":"fixture offline"}'});
  if(subscribeFails&&route==='/api/mirror/subscribe')return request.respond({status:503,contentType:'application/json',body:'{"error":"fixture mirror unavailable"}'});
  request.continue();
 };
 await page.setRequestInterception(true);page.on('request',handleRequest);
 await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
 await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt'));
 const question=host.message('question','user','检查项目并持续显示状态');
 const managed={...host.message('managed','user','自动执行 · 准备验收\n检查手机交互'),autonomyControl:true};
 host.runtime('waitingUser');host.setMessages([managed,question]);host.setAttention('原设置 Astra / Max，当前 Sol / Low');host.emitMirror([]);
 await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
 const tap=selector=>page.$eval(selector,node=>node.click());
 const send=async text=>{await page.$eval('#input',(node,value)=>{node.value=value;node.dispatchEvent(new Event('input',{bubbles:true}));},text);await tap('#send-btn');};
 await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
 await page.waitForSelector('#messages [data-msg-id="question"]');
 await page.waitForSelector('#autonomy-attention:not([hidden])');
 assert.match(await page.$eval('#autonomy-attention',el=>el.textContent),/Astra.*Sol/);
 const control='#messages [data-msg-id="managed"]';
 assert.equal(await page.$eval(control+' details',el=>el.open),false);
 assert.equal(await page.$eval(control+' .autonomy-task-preview',el=>el.innerText),'检查手机交互');
 await page.screenshot({path:path.join(out,'managed-task-paused.png')});
 await tap(control+' summary');
 assert.equal(await page.$eval(control+' p',el=>el.innerText),'检查手机交互');
 assert.equal(await page.$(control+' .msg-resend'),null);
 host.setMessages([question]);host.setAttention('');host.emitState();
 await page.waitForSelector('#autonomy-attention',{hidden:true});
 record('host controls expand without resending and the attention reason clears on resume');
 await send('开始执行，没有镜像步骤也显示状态');
 await page.waitForSelector('#turn-dock #stop-btn:not([hidden])');
 assert.equal(await page.$('#replying-bar'),null,'The independent reply bar is removed');
 assert.equal(await page.$eval('#turn-live',node=>node.classList.contains('status-only')),true);
 assert.equal(await page.$eval('.turn-live-head',node=>node.disabled),true,'No invented execution rows or empty disclosure');
 assert.match(await page.$eval('.turn-live-elapsed',node=>node.textContent),/2 分钟/);
 assert.equal(await page.$eval('#wait-bar',node=>node.hidden),true);
 assert.equal(await page.$('.turn-live-head #stop-btn'),null,'Stop is a sibling of the disclosure button');
 for(const theme of ['light','dark'])for(const width of [320,390,430]){
  await page.evaluate(theme=>lingerMobileApplyTheme(theme),theme);await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  const bounds=await page.$eval('.turn-live-header',node=>{const r=node.getBoundingClientRect(),stop=node.querySelector('#stop-btn').getBoundingClientRect(),title=node.querySelector('.turn-live-head').getBoundingClientRect();return {width:r.width,height:r.height,stopW:stop.width,stopH:stop.height,overlap:title.right-stop.left,overflow:document.documentElement.scrollWidth-innerWidth};});
  assert.ok(bounds.height<=72&&bounds.stopW>=44&&bounds.stopH>=44&&bounds.overlap<=0&&bounds.overflow<=1,JSON.stringify(bounds));
  await page.screenshot({path:path.join(out,width+'-'+theme+'-empty.png')});
 }
 record('Accepted sends show one compact header with elapsed time and a separate 44px stop target, 320/390/430 light/dark');

 await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});await page.evaluate(()=>lingerMobileApplyTheme('light'));
 const think={bubbleId:'think',kind:'think',status:'loading',live:true,detail:'正在检查项目配置。'};
 host.emitMirror([think]);await page.waitForFunction(()=>document.querySelector('.turn-live-label')?.textContent==='正在思考');
 assert.equal(await page.$eval('.turn-step-activity',node=>node.parentElement.dataset.stepId),'think');
 const tool=host.tool('check');host.emitMirror([{...think,status:'completed',live:false},tool]);
 await page.waitForFunction(()=>document.querySelector('.turn-live-label')?.textContent.includes('正在执行'));
 assert.equal(await page.$eval('.turn-step-activity',node=>node.parentElement.dataset.stepId),tool.bubbleId,'The run indicator moves to the actual active step');
 await page.$eval('.turn-step-activity',node=>{
  const body=node.closest('.turn-live-steps');body.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:-200}));
  body.scrollTop+=node.getBoundingClientRect().top-body.getBoundingClientRect().top-8;
 });
 await page.waitForSelector('#turn-live[data-activity="step"]');
 assert.equal(await page.$eval('.turn-step-activity',node=>getComputedStyle(node).animationName),'turn-status-spin');
 assert.equal(await page.$eval('.activity-pulse',node=>getComputedStyle(node,'::before').animationName),'none');
 await tap('.turn-live-head');
 assert.equal(await page.$eval('.turn-live-head',node=>node.getAttribute('aria-expanded')),'false');
 host.emitState();host.emitMirror([{...tool,status:'completed'}]);
 await page.waitForFunction(()=>document.querySelector('.turn-live-label')?.textContent==='正在处理');
 assert.ok(await page.$('#turn-live[data-activity="header"]'),'The header shows activity between completed tools and the next step');
 assert.equal(await page.$('.turn-step-activity'),null,'The gap does not invent a running step');
 assert.equal(await page.$eval('.turn-live-head',node=>node.getAttribute('aria-expanded')),'false');
 host.emitMirror([{bubbleId:'reply',kind:'text',status:'loading',live:true,detail:'正在整理真实收到的结果。'}]);
 await page.waitForFunction(()=>document.querySelector('.turn-live-label')?.textContent==='正在回复');
 await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
 assert.equal(await page.$eval('.activity-pulse',node=>getComputedStyle(node,'::before').animationName),'none');
 await page.emulateMediaFeatures([]);
 assert.equal(await page.$eval('.activity-pulse',node=>getComputedStyle(node,'::before').animationName),'turn-status-spin');
 await page.screenshot({path:path.join(out,'390-collapsed-reply.png')});
 record('Think/tool/reply phases, tool gaps, explicit collapse and reduced motion keep one truthful status');

 const disclosure=await page.$eval('.turn-live-head',node=>node.getAttribute('aria-expanded'));
 await page.focus('#stop-btn');await page.keyboard.press('Enter');assert.equal(await page.$eval('#stop-btn',node=>node.textContent),'确认停止？');
 host.emitMirror([{bubbleId:'reply',kind:'text',status:'loading',live:true,detail:'镜像正文更新时，保留停止确认与键盘焦点。'}]);host.emitState();await wait(80);
 assert.equal(await page.$eval('#stop-btn',node=>node.textContent),'确认停止？','Ordinary frames do not disarm confirmation');
 assert.equal(await page.$eval('#stop-btn',node=>node===document.activeElement),true,'Changing execution rows does not steal focus from stop');
 assert.equal(await page.$eval('.turn-live-head',node=>node.getAttribute('aria-expanded')),disclosure,'Stop does not toggle disclosure');
 await tap('#stop-btn');await page.waitForFunction(()=>document.getElementById('stop-btn').disabled);
 while(!heldStops.length)await wait(10);
 host.emitState();await wait(80);
 assert.equal(await page.$eval('#stop-btn',node=>node.textContent),'停止中…');
 assert.equal(await page.$eval('.turn-live-label',node=>node.textContent),'正在停止…');
 await tap('#stop-btn');assert.equal(stopRequests.length,1,'Pending stop cannot be sent twice');
 assert.equal(stopRequests[0].sessionId,host.sid);
 await page.screenshot({path:path.join(out,'390-stopping.png')});
 await heldStops.shift().respond({status:200,contentType:'application/json',body:'{"ok":false,"error":"fixture stop failure"}'});
 await page.waitForFunction(()=>!document.getElementById('stop-btn').disabled&&document.getElementById('stop-btn').textContent==='停止');
 assert.equal(await page.$eval('.turn-live-feedback',node=>node.textContent),'停止失败，可重试');
 assert.equal(await page.$eval('.turn-live-feedback',node=>node.title),'fixture stop failure');
 assert.equal(await page.$eval('.turn-live-head',node=>node.getAttribute('aria-expanded')),disclosure);
 record('Stop preserves disclosure and confirmation across frames, blocks duplicates and recovers from failure');

 await tap('#stop-btn');await tap('#back-btn');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.other+'"]');
 await page.waitForSelector('#wait-stop-btn');assert.equal(await page.$eval('#wait-stop-btn',node=>node.textContent),'停止','A different session never inherits confirmation');
 await tap('#back-btn');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
 await page.waitForSelector('#turn-dock #stop-btn:not([hidden])');
 assert.equal(await page.$eval('#stop-btn',node=>node.textContent),'停止');
 record('Session switching resets stop confirmation without transferring ownership');

 transportDown=true;for(const stream of host.streams)stream.destroy();
 await page.waitForFunction(()=>document.getElementById('app').classList.contains('is-offline'));
 assert.equal(await page.$eval('.turn-live-label',node=>node.textContent),'连接中断，正在重连');
 assert.equal(await page.$eval('#turn-live',node=>node.getAttribute('aria-busy')),'false');
 assert.equal(await page.$eval('#turn-live',node=>node.dataset.activity),'offline');
 assert.equal(await page.$eval('#stop-btn',node=>node.disabled),true);
 assert.equal(await page.$eval('.activity-pulse',node=>getComputedStyle(node,'::before').animationName),'none');
 transportDown=false;await page.evaluate(()=>window.dispatchEvent(new Event('online')));
 await page.waitForFunction(()=>!document.getElementById('app').classList.contains('is-offline'));
 await page.waitForFunction(()=>!!document.querySelector('#turn-live[data-activity="header"], #turn-live[data-activity="step"]'));
 record('Confirmed connection loss shows reconnecting instead of pretending execution is live, and recovers');

 subscribeFails=true;
 await tap('#back-btn');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
 await page.waitForSelector('#turn-dock #stop-btn:not([hidden])');
 assert.ok(await page.$('#turn-live #stop-btn:not([hidden])'));
 subscribeFails=false;
 record('Unavailable automatic mirror subscriptions still retain the runtime and stop header');

 host.emitMirror([{...tool,status:'loading'}]);await page.waitForFunction(()=>!document.getElementById('turn-live').classList.contains('status-only'));
 host.runtime('waitingUser');host.emitState();
 await page.waitForFunction(()=>document.getElementById('chat-screen').hidden||document.querySelector('#turn-live')?.classList.contains('settled'));
 if(await page.$eval('#chat-screen',node=>node.hidden)){
  await tap('#status-filter [data-status="all"]');await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
 }
 await page.waitForFunction(()=>document.querySelector('#turn-live')?.classList.contains('settled')).catch(async error=>{
  console.error(JSON.stringify(await page.evaluate(()=>({chatHidden:document.getElementById('chat-screen').hidden,turn:document.getElementById('turn-live').outerHTML,messages:[...document.querySelectorAll('#messages .msg')].map(node=>node.dataset.msgId),waitHidden:document.getElementById('wait-bar').hidden,context:window.lingerAutonomousContext?.()}))));throw error;
 });
 assert.equal(await page.$eval('#turn-live',node=>node.dataset.activity),'waiting');
 assert.equal(await page.$eval('.turn-live-label',node=>node.textContent),'等待你的确认');
 assert.equal(await page.$eval('.activity-pulse',node=>getComputedStyle(node,'::before').animationName),'none');
 assert.equal(await page.$eval('#stop-btn',node=>node.hidden),true);
 assert.equal(await page.$eval('.turn-live-elapsed',node=>node.hidden),true);
 assert.equal(await page.$eval('#turn-live',node=>node.parentElement.id),'messages');
 host.messages.push(host.message('final-answer','assistant','项目检查完成。'));host.emitState();
 await page.waitForSelector('#messages [data-msg-id="final-answer"]');
 host.emitMirror([{...tool,status:'loading'}]);await wait(80);assert.equal(await page.$eval('#turn-live',node=>node.dataset.activity),undefined);
 await page.screenshot({path:path.join(out,'390-completed.png')});
 record('Completion stops loading, folds into history and ignores stale loading records');

 // No composer mapping is required to control a known replying session.
 await tap('#back-btn');await page.close();host.engine('cursor');host.runtime('replying');host.setMessages([host.message('cursor-question','user','无镜像映射的运行中会话')]);host.emitMirror([]);
 const cursor=await browser.newPage();cursor.on('pageerror',error=>host.errors.push(error.message));
 await cursor.setRequestInterception(true);cursor.on('request',handleRequest);
 await cursor.setViewport({width:320,height:568,isMobile:true,hasTouch:true});
 await cursor.evaluateOnNewDocument(()=>{
  const prefix='linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.';
  localStorage.setItem(prefix+'linger.mobile.clientEngine.v1','cursor');
  localStorage.setItem(prefix+'linger.mobile.statusFilter.v1','all');
 });
 await cursor.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
 await cursor.waitForSelector('.session-item[data-session-id="unmapped-session"]');await cursor.$eval('.session-item[data-session-id="unmapped-session"]',node=>node.click());
 await cursor.waitForSelector('#turn-dock #turn-live.status-only #stop-btn:not([hidden])');
 assert.equal(await cursor.$('#mirror-btn'),null);
 await cursor.screenshot({path:path.join(out,'320-no-composer.png')});
 record('Replying clients without a mirror composer retain the same controls');
 await cursor.click('#stop-btn');await cursor.click('#stop-btn');
 await cursor.waitForFunction(()=>document.querySelector('#turn-live')?.dataset.activity==='stopping');
 const stopDeadline=Date.now()+3000;while(!heldStops.length&&Date.now()<stopDeadline)await wait(10);
 assert.equal(heldStops.length,1);
 await heldStops.shift().respond({status:200,contentType:'application/json',body:'{"ok":true}'});
 await cursor.waitForFunction(()=>document.querySelector('.turn-live-label')?.textContent==='已停止');
 assert.equal(await cursor.$eval('#chat-screen',node=>node.hidden),false);
 assert.equal(await cursor.$eval('#stop-btn',node=>node.hidden),true);
 host.emitState();await cursor.waitForFunction(()=>document.querySelector('#turn-live')?.dataset.activity==='stopped');
 await cursor.screenshot({path:path.join(out,'320-stopped-no-composer.png')});
 record('A confirmed stop with no mirror stays in chat, even with an older replying frame');
 assert.deepEqual(host.errors,[]);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 for(const request of heldStops)await request.abort().catch(()=>{});
 host.releaseViews();host.releaseSends();host.releaseImages();if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();await new Promise(resolve=>host.server.close(resolve));
 fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({ok:!process.exitCode,results,errors:host.errors},null,2));
});
