// Real phone resources with isolated HTTP/SSE. No native WebView or model calls.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const http = require('node:http'), {pathToFileURL} = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const browserRuntime = require('./decision-test-runtime.cjs');
const puppeteer = browserRuntime.puppeteer();
const sid = 'chatgpt-chat-scroll', other = 'chatgpt-other-scroll', streams = new Set(), errors = [];
const out = path.resolve(__dirname, '../.linger-recon/mobile-chat-scroll');
let files, browser, messages, runtime, steps = [], revision = 0, delayedImages = [], imageReady = false;
let viewReleases = [], holdView = false, viewRequests = 0, holdSend = false, sendReleases = [], sendRequests = 0;
const message = (id, role, body) => ({id,role,body,ts:1700000000000 + ++revision});
const tool = (id, status='loading') => ({bubbleId:id,kind:'tool',label:'任务 '+id,status,detail:'执行日志\n'.repeat(30)});
const snapshot = () => ({composerId:sid,order:steps.map(row=>row.bubbleId),steps,totalSteps:steps.length});
function state(view=sid) {
  const session = {id:sid,platform:'chatgpt',title:'聊天滚动专项',messages,messageCount:messages.length,lastTs:revision};
  const second = {id:other,platform:'chatgpt',title:'切换隔离',messages:[message('other-answer','assistant','另一个会话')],messageCount:1};
  const front = runtime==='waitingUser'?{requestId:'chat-scroll-wait',sessionId:sid,expiresAt:Date.now()+60000,parked:false,index:0,pendingCount:1}:null;
  return {sessions:[session,second],viewSessionId:view,activeSession:view===sid?session:view===other?second:null,
    bridgeConnected:true,chatgptPortUp:true,waitSnapshot:{activeSessionId:view,front:view===sid?front:null,pendingWaits:front?[front]:[],sessionFronts:front?{[sid]:front}:{},sessionQueueCounts:front?{[sid]:1}:{},sessionRuntimeStatuses:{[sid]:{status:runtime,since:1},[other]:{status:'waitingUser',since:1}}},
    busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},composerLive:{},outbox:[],outboxCounts:{},ts:Date.now()};
}
const emitState = (view=sid) => { for (const stream of streams) stream.write('event: state\ndata: '+JSON.stringify(state(view))+'\n\n'); };
function emitMirror(rows) {
  steps=rows.map((row,i)=>({...row,sequence:i,revision:String(++revision)}));
  for (const stream of streams) stream.write('event: mirror\ndata: '+JSON.stringify(snapshot())+'\n\n');
}
const server = http.createServer(async(req,res)=>{
  try {
    const url = new URL(req.url,'http://fixture'), route=url.pathname;
    let raw='';for await (const chunk of req) raw+=chunk;const q=raw?JSON.parse(raw):{};
    const json = value => {if(!res.destroyed){res.setHeader('content-type','application/json');res.end(JSON.stringify(value));}};
    if(route==='/api/connection')return json({ok:true,workspaceId:'chat-scroll-fixture',userId:'fixture-user',generation:1,capabilities:['workspace-guard-v1']});
    if(route==='/api/events') {res.writeHead(200,{'content-type':'text/event-stream'});streams.add(res);res.on('close',()=>streams.delete(res));return res.write('event: state\ndata: '+JSON.stringify(state(null))+'\n\n');}
    if(route==='/api/view') {viewRequests++;if(holdView&&q.sessionId)await new Promise(resolve=>viewReleases.push(resolve));return json({ok:true,frame:state(q.sessionId)});}
    if(route==='/api/state')return json(state(url.searchParams.get('view')));
    if(route==='/api/reply') {
      sendRequests++;if(holdSend)await new Promise(resolve=>sendReleases.push(resolve));
      messages.push(message('local-user-'+sendRequests,'user',q.text));runtime='replying';emitState();
      return json({ok:true,requestId:q.requestId});
    }
    if(route==='/api/session-model')return json({ok:true,engine:'chatgpt',model:'fixture',models:[],params:[]});
    if(route==='/api/mirror/subscribe'||route==='/api/mirror/get')return json(snapshot());
    if(route==='/api/mirror/archive')return json(q.kind==='native'?{steps,cursor:revision,totalSteps:steps.length,reset:!q.since,sourceGeneration:'chat-scroll'}:{body:{kind:'none'}});
    if(route==='/delayed.svg') {
      if(!imageReady)await new Promise(resolve=>delayedImages.push(resolve));
      res.setHeader('content-type','image/svg+xml');return res.end('<svg xmlns="http://www.w3.org/2000/svg" width="300" height="900"><rect width="300" height="900" fill="#536dca"/></svg>');
    }
    if(route.startsWith('/api/'))return json({ok:true,commands:[],clients:[],steps:[]});
    const file=files.get(route==='/'?'/index.html':route);if(!file){res.statusCode=404;return res.end();}
    res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':file.endsWith('.woff2')?'font/woff2':file.endsWith('.png')?'image/png':'text/html');res.end(fs.readFileSync(file));
  }catch(error){if(!res.destroyed){res.statusCode=500;res.end(JSON.stringify({error:error.message}));}}
});
const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const jumpTop = '#chat-history-jumps [data-chat-edge="top"]';
const jumpBottom = '#chat-history-jumps [data-chat-edge="bottom"]';
const waitForJump = (page, edge) => page.waitForFunction(expected => {
  const controls = document.getElementById('chat-history-jumps');
  const buttons = controls?.querySelectorAll('button');
  return buttons?.length === 1 && (controls.inert ? null : buttons[0].dataset.chatEdge) === expected;
}, {}, edge);
const releaseViews=()=>{holdView=false;for(const resolve of viewReleases)resolve();viewReleases=[];};
const releaseSends=()=>{holdSend=false;for(const resolve of sendReleases)resolve();sendReleases=[];};
const releaseImages=()=>{imageReady=true;for(const resolve of delayedImages)resolve();delayedImages=[];};
const results=[];
(async()=>{
  files=(await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  fs.mkdirSync(out,{recursive:true});await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  browser=await puppeteer.launch({executablePath:browserRuntime.browserPath(),headless:true});
  for(const width of [320,390,430]) {
    runtime='waitingUser';steps=[];imageReady=false;
    messages=Array.from({length:64},(_,i)=>message('history-'+i,i%2?'assistant':'user',('历史消息 '+i+'，用于阅读位置验收。\n\n').repeat(3)));
    messages.push(message('long-answer','assistant',('最新长回复，打开详情应直接看到末尾。\n\n').repeat(55)+'最新内容末尾'));
    const page=await browser.newPage();page.setDefaultTimeout(12000);page.on('pageerror',error=>errors.push(error.message));
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    await page.evaluateOnNewDocument(width => {
      localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'chat-scroll-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.theme.v1', width === 390 ? 'light' : 'dark');
    }, width);
    await page.goto('http://127.0.0.1:'+server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
    const tap=selector=>page.$eval(selector,node=>node.click());
    await page.waitForSelector('.session-item[data-session-id="'+sid+'"]');await tap('.session-item[data-session-id="'+sid+'"]');
    await page.waitForSelector('#messages [data-msg-id="long-answer"]');await sleep(750);
    const position=(capture=true)=>page.$eval('#messages',(box,capture)=>{
      const top=box.getBoundingClientRect().top;
      const row=Array.from(box.children).find(row=>row.matches('.msg')&&row.getBoundingClientRect().bottom>top);
      const value={top:box.scrollTop,max:box.scrollHeight-box.clientHeight,id:row?.dataset.msgId,offset:row?.getBoundingClientRect().top};
      if(capture){
        if(window.__chatTrace){cancelAnimationFrame(window.__chatTrace.frame);clearTimeout(window.__chatTrace.timer);}
        const trace=window.__chatTrace={before:value,samples:[]};
        // RAF precedes ResizeObserver/layout recovery. Sample after that render
        // phase, so a pre-paint measurement is not mistaken for a visible jump.
        const sample=()=>{trace.frame=requestAnimationFrame(()=>{trace.timer=setTimeout(()=>{
          const current=Array.from(box.children).find(row=>row.dataset.msgId===value.id);
          trace.samples.push(current?current.getBoundingClientRect().top:null);
          sample();
        },0);});};sample();
      }
      return value;
    },capture);
    const latest=async label=>{await sleep(120);const p=await position();assert.ok(Math.abs(p.max-p.top)<2,label+': '+JSON.stringify(p));};
    const stable=async(before,label)=>{
      await sleep(160);const after=await page.$eval('#messages',(box,id)=>{
        const row=Array.from(box.children).find(row=>row.dataset.msgId===id);
        return {top:box.scrollTop,max:box.scrollHeight-box.clientHeight,id:row?.dataset.msgId,offset:row?.getBoundingClientRect().top};
      },before.id),samples=await page.evaluate(()=>window.__chatTrace.samples);
      assert.equal(after.id,before.id,label+' keeps the message anchor');
      const drift=Math.max(Math.abs(after.offset-before.offset),...samples.map(offset=>offset===null?Infinity:Math.abs(offset-before.offset)));
      assert.ok(drift<2,label+': '+JSON.stringify({before,after,drift}));results.push({width,label,drift,frames:samples.length});
    };
    await latest('Entry lands at the end of a long reply');
    await waitForJump(page, null);
    if (width === 430) await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await page.$eval('#messages', box => { box.scrollTop /= 2; });
    await sleep(120);
    await waitForJump(page, null);
    const viewport = await page.$eval('#messages', box => box.getBoundingClientRect().toJSON());
    const swipeX = viewport.x + viewport.width / 2, swipeY = viewport.y + viewport.height / 2;
    const swipe = async direction => {
      const finger = await page.touchscreen.touchStart(swipeX, swipeY);
      for (let step = 1; step <= 5; step++) {
        await finger.move(swipeX, swipeY + step * 20 * direction);
        await sleep(50);
      }
      await finger.end();
    };
    await swipe(-1);
    await waitForJump(page, 'bottom');
    const bottomX = await page.$eval(jumpBottom, button => button.getBoundingClientRect().x);
    await swipe(1);
    await waitForJump(page, 'top');
    assert.equal(await page.$eval(jumpTop, button => button.getBoundingClientRect().x), bottomX,
      'The single button stays in place when the scroll direction reverses');
    const positions = await page.$eval(jumpTop, button => {
      const execution = document.getElementById('turn-jump');
      const before = button.getBoundingClientRect();
      execution.hidden = false;
      const after = button.getBoundingClientRect();
      execution.hidden = true;
      return [[before.x, before.y], [after.x, after.y]];
    });
    assert.deepEqual(positions[0], positions[1], 'Showing the execution shortcut leaves the history button in place');
    assert.ok(await page.$eval(jumpTop, button => {
      const rect = button.getBoundingClientRect(), viewport = document.querySelector('#messages').getBoundingClientRect();
      return rect.width >= 44 && rect.height >= 44 && rect.right <= viewport.right && rect.bottom <= viewport.bottom;
    }), 'Jump controls fit inside the transcript with a full touch target');
    await page.waitForFunction(() => getComputedStyle(document.querySelector('#chat-history-jumps')).opacity === '1');
    await page.screenshot({ path: path.join(out, width + '-jump-controls.png') });
    await page.tap(jumpTop);
    await page.waitForFunction(() => {
      const box = document.querySelector('#messages');
      return box.scrollTop <= 1 && box.querySelector('.msg')?.dataset.msgId === 'history-0';
    });
    await waitForJump(page, null);
    assert.equal(await page.$eval('#chat-history-jumps', controls => getComputedStyle(controls).visibility), 'hidden',
      'An unavailable button disappears as soon as it stops accepting taps');
    await swipe(-1);
    await waitForJump(page, 'bottom');
    if (width === 390) {
      await page.waitForFunction(() => getComputedStyle(document.querySelector('#chat-history-jumps')).opacity === '1');
      await page.screenshot({ path: path.join(out, '390-jump-latest.png') });
    }
    await page.tap(jumpBottom);
    await latest('Bottom button returns to the latest chat message');
    await waitForJump(page, null);
    if (width === 390) {
      const client = await page.createCDPSession();
      try {
        const touch = (type, point, timestamp) => client.send('Input.dispatchTouchEvent', {
          type, touchPoints: point ? [{ ...point, id: 1 }] : [], timestamp,
        });
        const buttonCenter = () => page.$eval('#chat-history-jumps button', button => {
          const bounds = button.getBoundingClientRect();
          return { x: bounds.x + bounds.width / 2, y: bounds.y + bounds.height / 2 };
        });
        for (const edge of ['top', 'bottom']) {
          await page.$eval('#messages', box => { box.scrollTop = (box.scrollHeight - box.clientHeight) / 2; });
          await sleep(100);
          const fingerDirection = edge === 'top' ? 1 : -1;
          const y = viewport.y + viewport.height * (edge === 'top' ? .21 : .79);
          const timestamp = Date.now() / 1000;
          // A fast touch sequence with input timestamps produces compositor inertia.
          await touch('touchStart', { x: swipeX, y }, timestamp);
          for (let step = 1; step <= 6; step++) {
            await touch('touchMove', { x: swipeX, y: y + step * 42 * fingerDirection }, timestamp + step * .008);
          }
          await touch('touchEnd', null, timestamp + .049);
          const released = await page.$eval('#messages', box => box.scrollTop);
          await page.waitForFunction((released, direction) =>
            (released - document.getElementById('messages').scrollTop) * direction > 4,
          { timeout: 1500 }, released, fingerDirection);
          await waitForJump(page, edge);
          await touch('touchStart', await buttonCenter());
          await touch('touchEnd');
          await page.waitForFunction(edge => {
            const box = document.getElementById('messages');
            return edge === 'top' ? box.scrollTop <= 1 : box.scrollHeight - box.clientHeight - box.scrollTop <= 2;
          }, { timeout: 1500 }, edge);
          await waitForJump(page, null);
        }

        await page.$eval('#messages', box => { box.scrollTop = (box.scrollHeight - box.clientHeight) / 2; });
        await swipe(1);
        await waitForJump(page, 'top');
        const button = await buttonCenter();
        await touch('touchStart', button);
        await touch('touchMove', { x: button.x - 24, y: button.y });
        await touch('touchEnd');
        await sleep(180);
        assert.ok((await position(false)).top > 100, 'Dragging off the jump button cancels the press');
        await swipe(-1);
        await waitForJump(page, 'bottom');
        await page.tap(jumpBottom);
        await latest('A cancelled touch leaves the next jump usable');
      } finally {
        await client.detach();
      }
    }
    if (width === 430) {
      assert.equal(await page.$eval('#chat-history-jumps', controls => getComputedStyle(controls).transitionDuration), '0s');
      await page.emulateMediaFeatures([]);
    }
    // Near-bottom alone must never grant permission to scroll on the next frame.
    await page.$eval('#messages',box=>box.scrollTop=box.scrollHeight-box.clientHeight-30);await sleep(60);
    let before=await position();emitState();await stable(before,'Unchanged state near bottom');
    runtime='replying';emitState();emitMirror([tool('live-0')]);
    await page.waitForSelector('#turn-live:not([hidden])');await stable(before,'Mirror appears without moving chat');
    for(let i=1;i<=5;i++) {emitMirror([tool('live-'+i,i%2?'completed':'loading')]);await sleep(60);}
    await stable(before,'Mirror progress and terminal steps do not move chat');
    runtime='waitingUser';emitState();await stable(before,'Runtime completes without a chat reply');
    // Manual history reading remains anchored across the same mirror changes.
    await page.$eval('#messages',box=>{box.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:-600}));box.scrollTop=600;});await sleep(60);
    before=await position();runtime='replying';emitState();emitMirror([tool('history-live')]);await stable(before,'Mirror while reading history');
    messages.push(message('remote-user','user','从另一端发来的用户消息'));emitState();await stable(before,'User message does not jump to latest');
    messages.push(message('new-answer','assistant','新回复正文\n\n'.repeat(45)));emitState();
    await page.waitForSelector('#messages [data-msg-id="new-answer"]');await stable(before,'Streaming reply waits for completion');
    runtime='waitingUser';emitState();await latest('Completed assistant reply jumps to latest');
    before=await position();emitMirror([tool('after-reply','completed')]);await stable(before,'Late mirror frame after reply');
    // Once read, the same reply must not re-trigger on metadata or reconnect.
    await page.$eval('#messages',box=>box.scrollTop=900);await sleep(60);before=await position();
    messages.at(-1).followups=['查看结果'];messages.at(-1).ts+=100;emitState();await stable(before,'Reply metadata does not count as a new reply');
    // Same assistant ID with a new body (Grok-style replacement) counts once.
    messages.at(-1).body+='\n回复补充内容';emitState();await latest('Revised assistant body jumps once');
    // A new question clears the preceding turn's unfinished reply signal.
    // Late hydration of that old answer must not be mistaken for this turn.
    await page.$eval('#messages',box=>box.scrollTop=900);await sleep(60);before=await position();
    const precedingAnswer=messages.at(-1);
    runtime='replying';precedingAnswer.body+='\n上一回合仍在写入';emitState();
    await stable(before,'Preceding reply stays pending while replying');
    messages.push(message('unanswered-user','user','新问题尚未收到回复'));emitState();
    await stable(before,'New question clears the preceding pending completion');
    runtime='waitingUser';emitState();await stable(before,'Unanswered question does not complete an old pending reply');
    precedingAnswer.body+='\n上一回合迟到的正文补齐';emitState();
    await stable(before,'Old reply hydration after a new question does not jump');
    runtime='replying';messages.push(message('first-current-answer','assistant','新问题的首个真实回复\n\n'.repeat(30)));emitState();
    await page.waitForSelector('#messages [data-msg-id="first-current-answer"]');
    await stable(before,'First current reply waits for its own completion');
    runtime='waitingUser';emitState();await latest('First current reply still jumps when completed');
    // Late media above the reader must preserve their visible row.
    await page.$eval('#messages',box=>box.scrollTop=900);await sleep(60);before=await position();
    messages[1]={...messages[1],body:messages[1].body+'\n![延迟图片](http://127.0.0.1:'+server.address().port+'/delayed.svg)'};emitState();
    await page.waitForSelector('#messages img');releaseImages();
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('#messages img')).every(img=>img.complete));
    await stable(before,'Late image above the reading anchor');
    // Beginning-of-history also survives a disappearing top process panel.
    runtime='replying';emitState();emitMirror([tool('top-reading')]);await sleep(100);
    await page.$eval('#messages',box=>box.scrollTop=0);await sleep(60);before=await position();
    runtime='waitingUser';emitState();await stable(before,'Mirror hides while at the beginning of history');
    // Exercise the real composer and pending->authoritative message adoption.
    const previousUser=messages.findLast(row=>row.role==='user');
    const previousStep={...tool('previous-round'),facet:{sourceUserId:previousUser.id}};
    emitMirror([previousStep]);
    await page.waitForSelector('#messages > #turn-live.settled .turn-live-head');
    await tap('#messages > #turn-live .turn-live-head');
    await page.waitForSelector('#messages > #turn-live [data-step-id="previous-round"]');
    await page.waitForFunction(()=>!document.getElementById('turn-live').classList.contains('disclosing'));
    if(width===390) await page.$eval('#messages',box=>{box.scrollTop=box.scrollHeight;});
    else {
      const box=await page.$eval('#messages',box=>box.getBoundingClientRect().toJSON());
      await page.mouse.move(box.x+box.width/2,box.y+box.height/2);await page.mouse.wheel({deltaY:150});
    }
    await sleep(100);
    const beforeSend = await position(false);
    if (width !== 390) assert.ok(beforeSend.max - beforeSend.top > 100, 'Reader is away from the latest messages before sending');
    holdSend=true;const sending=sendRequests;
    await page.$eval('#input',input=>{input.value='隔离夹具里的发送消息';input.dispatchEvent(new Event('input',{bubbles:true}));});
    const sendGap = await page.$eval('#send-btn', button => {
      button.click();
      const box = document.getElementById('messages');
      return box.scrollHeight - box.clientHeight - box.scrollTop;
    });
    assert.ok(Math.abs(sendGap) < 2, 'Sending immediately jumps to the latest position: ' + sendGap);
    await page.waitForSelector('#messages .msg-pending');
    const pendingPosition = await page.$eval('#messages', box => {
      const bubble = box.querySelector('.msg-pending .bubble').getBoundingClientRect();
      const viewport = box.getBoundingClientRect();
      return { gap: box.scrollHeight - box.clientHeight - box.scrollTop, visible: bubble.top < viewport.bottom && bubble.bottom > viewport.top };
    });
    assert.ok(Math.abs(pendingPosition.gap) < 2 && pendingPosition.visible, 'The sent question is visible before the server responds: ' + JSON.stringify(pendingPosition));
    await waitForJump(page, null);
    const executionWhileSending=()=>page.$eval('#turn-dock #turn-live',(node,key)=>{
      const previous=document.querySelector('#messages > .turn-history[data-turn-user-key="'+key+'"]');
      return {label:node.querySelector('.turn-live-label').textContent,steps:[...node.querySelectorAll('.turn-step')].map(row=>row.dataset.stepId),
        previousOpen:previous?.querySelector('.turn-live-head')?.getAttribute('aria-expanded')==='true'};
    },previousUser.id);
    const waitingForEcho={label:'正在处理',steps:[],previousOpen:true};
    assert.deepEqual(await executionWhileSending(),waitingForEcho,'Sending never replays the completed turn, even if a stale step still says loading');
    assert.equal(sendRequests,sending+1);
    if(width===390) await page.screenshot({path:path.join(out,'390-send-awaiting-echo.png')});
    await page.$eval('#messages', box => {
      box.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'PageUp' }));
      box.scrollTop = 900;
    });
    await sleep(60);before=await position();
    emitState(null);
    emitMirror([{...previousStep,detail:'上一轮迟到的输出'},tool('new-round')]);
    await stable(before,'Execution updates respect history reading resumed after sending');
    assert.deepEqual(await executionWhileSending(),waitingForEcho,'Steps wait for their question before entering the execution panel');
    releaseSends();
    await page.waitForSelector('#messages [data-msg-id="local-user-'+sendRequests+'"]');await stable(before,'Pending message adoption does not move chat');
    await page.waitForSelector('#turn-dock [data-step-id="new-round"]');
    assert.deepEqual((await executionWhileSending()).steps,['new-round'],'After the echo only the current turn enters the dock');
    if(width===390) await page.screenshot({path:path.join(out,'390-send-executing.png')});
    messages.push(message('local-send-answer','assistant','发送后的真实聊天回复\n\n'.repeat(30)));runtime='waitingUser';emitState();await latest('Reply after local send jumps to latest');
    // Reentry uses cached content, but delayed authoritative transcript wins.
    await tap('#back-btn');holdView=true;const requested=viewRequests;
    await tap('.session-item[data-session-id="'+sid+'"]');await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    await sleep(400);assert.ok(viewRequests>requested);messages.push(message('late-open-answer','assistant','打开后才补齐的最新回复\n\n'.repeat(35)));releaseViews();
    await page.waitForSelector('#messages [data-msg-id="late-open-answer"]');await latest('Delayed transcript lands on latest');
    // Human input cancels all delayed initial positioning and image callbacks.
    await tap('#back-btn');await page.waitForFunction(() => !history.state?.view);holdView=true;
    await tap('.session-item[data-session-id="'+sid+'"]');await latest('Cached transcript opens at latest while the full frame is pending');
    await page.$eval('#messages',box=>{box.dispatchEvent(new KeyboardEvent('keydown',{bubbles:true,key:'PageUp'}));box.scrollTop=700;});await sleep(60);before=await position();
    messages.push(message('cancelled-open-answer','assistant','延迟完整记录\n\n'.repeat(35)));releaseViews();
    await page.waitForSelector('#messages [data-msg-id="cancelled-open-answer"]');await stable(before,'Keyboard cancels delayed entry positioning');
    await page.screenshot({path:path.join(out,width+'-reading.png')});
    // An old response and its positioning callback cannot affect another chat.
    await tap('#back-btn');holdView=true;await tap('.session-item[data-session-id="'+sid+'"]');await sleep(80);await tap('#back-btn');
    await tap('.session-item[data-session-id="'+other+'"]');releaseViews();
    await page.waitForSelector('#messages [data-msg-id="other-answer"]');await sleep(200);
    await waitForJump(page, null);
    assert.equal(await page.$eval('#chat-title',node=>node.textContent),'切换隔离');
    assert.equal(await page.$$eval('#messages .msg',nodes=>nodes.length),1,'Stale transcript does not cross session boundaries');
    // Entering an already-running conversation locates once, then stays put.
    await tap('#back-btn');runtime='replying';emitState();await tap('#status-filter [data-status="all"]');
    await tap('.session-item[data-session-id="'+sid+'"]');await page.waitForSelector('#messages [data-msg-id="cancelled-open-answer"]');
    await latest('Entry into a running conversation locates once');before=await position();
    emitMirror([tool('already-running')]);await stable(before,'Running entry does not enable continuous chat following');
    await page.screenshot({path:path.join(out,width+'-running.png')});
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
    await page.close();console.log('PASS: '+width+'px chat entry/send/reply scrolling and mirror/media anchors');
  }
  assert.deepEqual(errors,[]);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  releaseViews();releaseSends();releaseImages();
  const child = browser?.process();
  try { await browser?.close(); }
  finally {
    for (const stream of child?.stdio ?? []) stream?.destroy();
    for(const stream of streams)stream.end();server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({ok:!process.exitCode,results,errors},null,2));
  }
});
