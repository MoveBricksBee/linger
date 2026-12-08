// Real phone resources and transport; all messages stay in an isolated fixture.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const host=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>'))+`
 return {server,streams,errors,sid,other,message,tool,emitState,emitMirror,releaseViews,releaseSends,releaseImages,
   emitRaw(value){for(const stream of streams)stream.write('event: mirror\\ndata: '+JSON.stringify(value)+'\\n\\n');},
   configure(map){files=map;},setMessages(rows){messages=rows;},runtime(value){runtime=value;},get messages(){return messages;}};
`)(require,__dirname);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const out=path.resolve(__dirname,'../.linger-recon/mobile-turn-stream');
const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let browser;const results=[];
(async()=>{
 fs.mkdirSync(out,{recursive:true});
 host.configure((await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles());
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,windowsHide:true});
 for(const width of [320,390,430]) {
  host.runtime('waitingUser');host.setMessages([...Array.from({length:30},(_,i)=>host.message('history-'+i,i%2?'assistant':'user',('历史聊天 '+i+'\n\n').repeat(3))),host.message('question','user','检查项目并说明结果')]);host.emitMirror([]);
  const page=await browser.newPage();page.setDefaultTimeout(12000);page.on('pageerror',error=>host.errors.push(error.message));
  await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(width=>{
   localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt');
   localStorage.setItem('linger.mobile.theme.v1',width===390?'light':'dark');
  },width);
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  const tap=selector=>page.$eval(selector,node=>node.click());
  const statusOnly=()=>{const panel=document.getElementById('turn-live');return !panel.hidden&&panel.classList.contains('status-only')&&!panel.querySelector('[data-step-id]');};
  const settleDisclosure=()=>page.waitForFunction(()=>!document.getElementById('turn-live').getAnimations().some(animation=>animation.playState==='running'));
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('#messages [data-msg-id="question"]');await wait(150);
  host.runtime('replying');host.emitState();
  const first={bubbleId:'think-live',kind:'think',live:true,status:'loading',detail:'正在检查项目。'};
  host.emitMirror([first]);await page.waitForSelector('#turn-dock > #turn-live:not([hidden]) [data-step-id="think-live"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'question','The dock belongs to the latest question');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true','Initial running preview announces its visible details');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'false','Running execution can be explicitly folded with the keyboard');
  assert.equal(await page.$eval('#turn-live .turn-live-steps',node=>node.hidden),true,'Running fold hides the controlled details, not only older rows');
  host.emitState();host.emitMirror([first]);await wait(100);
  assert.equal(await page.$eval('#turn-live .turn-live-steps',node=>node.hidden),true,'Repeated running frames respect an explicit fold');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true','Running execution can be reopened with the keyboard');
  await settleDisclosure();
  assert.ok(await page.$eval('#turn-live .turn-live-steps',node=>!node.hidden&&node.getBoundingClientRect().height>30),'Reopened running details are visible');
  assert.equal(await page.$eval('#turn-jump',node=>node.hidden),true,'Docked execution stays visible without covering it with a navigation overlay');
  const contrast=await page.$eval('#turn-live .turn-step-stream',node=>{
   const channels=value=>{const canvas=document.createElement('canvas');canvas.width=canvas.height=1;const context=canvas.getContext('2d');context.fillStyle=value;context.fillRect(0,0,1,1);return Array.from(context.getImageData(0,0,1,1).data).slice(0,3);};
   const luminance=rgb=>rgb.map(value=>{value/=255;return value<=.04045?value/12.92:((value+.055)/1.055)**2.4;}).reduce((sum,value,i)=>sum+value*[.2126,.7152,.0722][i],0);
   const foreground=luminance(channels(getComputedStyle(node).color)),background=luminance(channels(getComputedStyle(node.closest('#turn-live')).backgroundColor));
   return (Math.max(foreground,background)+.05)/(Math.min(foreground,background)+.05);
  });assert.ok(contrast>=4.5,'Streaming body text remains readable in both themes');
  const target=first.detail+' 👨‍👩‍👧‍👦 e\u0301 '+('接收真实输出，保持聊天阅读位置。').repeat(16);
  await page.$eval('#turn-live [data-step-id="think-live"]',node=>window.__streamRow=node);
  await page.evaluate(target=>{
   const segmenter=new Intl.Segmenter(undefined,{granularity:'grapheme'});let length=0;
   window.__streamBoundaries=new Set([0]);for(const part of segmenter.segment(target)){length+=part.segment.length;window.__streamBoundaries.add(length);}
   window.__streamSamples=[];
   const sample=()=>{const text=document.querySelector('#turn-live .turn-step-stream')?.textContent||'';window.__streamSamples.push({text,valid:window.__streamBoundaries.has(text.length)});window.__streamFrame=requestAnimationFrame(sample);};
   window.__streamFrame=requestAnimationFrame(sample);
  },target);
  if (width===390) {
   await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:'light'}]);
   await page.evaluate(()=>{
    lingerMobileAppearance.selectPalette('celadon');
    lingerMobileApplyTheme('system');
   });
  }
  host.emitMirror([{...first,detail:target}]);await wait(100);host.emitState();
  if (width===390) {
   await page.emulateMediaFeatures([{name:'prefers-color-scheme',value:'dark'}]);
   await page.waitForFunction(()=>document.documentElement.dataset.theme==='dark'
    && document.documentElement.dataset.palette==='celadon');
  }
  await page.screenshot({path:path.join(out,width+'-streaming.png')});
  assert.equal(await page.$eval('#turn-live [data-step-id="think-live"]',node=>node===window.__streamRow),true,'State frames preserve the live row');
  await page.waitForFunction(target=>document.querySelector('#turn-live .turn-step-stream')?.textContent===target,{},target);
  const samples=await page.evaluate(()=>{cancelAnimationFrame(window.__streamFrame);return window.__streamSamples;});
  assert.ok(new Set(samples.map(row=>row.text)).size>=4,'A chunk is revealed across multiple frames');
  assert.ok(samples.every(row=>target.startsWith(row.text)&&row.valid),'Never invent text or split a grapheme');
  assert.ok(samples.every((row,i)=>!i||row.text.length>=samples[i-1].text.length),'Ordinary state updates never restart typing');
  const selectLivePrefix=()=>page.$eval('#turn-live .turn-step-stream',node=>{
   const range=document.createRange(),selection=getSelection();range.setStart(node.firstChild,0);range.setEnd(node.firstChild,6);
   selection.removeAllRanges();selection.addRange(range);return selection.toString();
  });
  const clearSelection=()=>page.evaluate(()=>getSelection().removeAllRanges());
  const selectedLive=await selectLivePrefix();host.emitState();await wait(100);
  assert.equal(await page.evaluate(()=>getSelection().toString()),selectedLive,'An unchanged state frame preserves selected live text for copying');
  await clearSelection();await selectLivePrefix();host.emitMirror([{...first,detail:target}]);await wait(100);
  assert.equal(await page.evaluate(()=>getSelection().toString()),selectedLive,'A same-content mirror revision preserves selected live text');
  await clearSelection();
  // Genuine later deltas reuse the node and preserve the main reading anchor.
  await page.$eval('#messages',box=>{box.dispatchEvent(new WheelEvent('wheel',{bubbles:true,deltaY:-600}));box.scrollTop=400;});await wait(60);
  const before=await page.$eval('#messages',box=>{
   const edge=box.getBoundingClientRect().top,row=Array.from(box.querySelectorAll(':scope > .msg')).find(row=>row.getBoundingClientRect().bottom>edge);
   return {id:row.dataset.msgId,y:row.getBoundingClientRect().top};
  });
  const grown=target+'\n'+('新的执行内容继续逐字出现。').repeat(10);
  await selectLivePrefix();host.emitMirror([{...first,detail:grown}]);await wait(150);
  assert.equal(await page.evaluate(()=>getSelection().toString()),selectedLive,'Later text does not erase the prefix someone is selecting');
  await clearSelection();
  await page.waitForFunction(text=>document.querySelector('#turn-live .turn-step-stream')?.textContent===text,{},grown);
  const after=await page.$eval('#messages',(box,id)=>Array.from(box.children).find(row=>row.dataset.msgId===id).getBoundingClientRect().top,before.id);
  assert.ok(Math.abs(after-before.y)<2,'Typing does not move history reading');
  assert.equal(await page.$eval('#turn-live [data-step-id="think-live"]',node=>node===window.__streamRow),true,'Stream revisions preserve the node');
  // Corrections replace immediately; reduced-motion output is never delayed.
  const corrected='修订后的公开阶段摘要';host.emitMirror([{...first,detail:corrected}]);
  await page.waitForFunction(text=>document.querySelector('#turn-live .turn-step-stream')?.textContent===text,{},corrected);
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  const reduced=corrected+' 无动画时完整呈现。'.repeat(30);host.emitMirror([{...first,detail:reduced}]);
  await page.waitForFunction(text=>document.querySelector('#turn-live .turn-step-stream')?.textContent===text&&!document.querySelector('#turn-live .is-typing'),{},reduced);
  await page.emulateMediaFeatures([]);
  const reset={bubbleId:'reset-think',kind:'think',status:'loading',live:true,detail:'新数据源的完整已接收内容'};
  host.emitRaw({composerId:host.sid,reset:true,sourceGeneration:'new-stream-source',order:[reset.bubbleId],steps:[reset],totalSteps:1});
  await page.waitForSelector('#turn-live [data-step-id="reset-think"] .turn-step-stream');
  assert.equal(await page.$eval('#turn-live .turn-step-stream',node=>node.textContent),reset.detail,'A reset cancels previous reveal work and displays its own snapshot');
  // Tool details keep the existing formatter and keyboard disclosure controls.
  const done={...first,detail:reduced,status:'completed',live:false,durationMs:2400};
  const tools=Array.from({length:8},(_,i)=>host.tool('command-'+i,'completed'));
  host.emitMirror([done,...tools]);await page.waitForFunction(()=>document.querySelectorAll('#turn-live .turn-step').length===9);
  await tap('#turn-live .turn-live-head');await tap('#turn-live .turn-live-head');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true');
  const final='检查完成，**所有验证通过**。';
  host.emitMirror([done,...tools,{bubbleId:'final-text',kind:'text',status:'loading',live:true,detail:final}]);
  await page.waitForSelector('#turn-live [data-step-id="final-text"]');
  host.messages.push(host.message('answer','assistant',final));host.runtime('waitingUser');host.emitState();
  await page.waitForSelector('#messages [data-msg-id="answer"]');await wait(150);
  assert.equal(await page.$eval('#turn-live',node=>node.nextElementSibling?.dataset.msgId),'answer','Final answer follows its process');
  assert.equal(await page.$eval('#messages [data-msg-id="answer"]',node=>node.parentElement.id==='messages'&&!node.closest('#turn-live')),true,'The final reply is a separate transcript message, outside execution details');
  assert.equal(await page.$$eval('#turn-live [data-step-id="final-text"]',rows=>rows.length),0,'Authoritative reply claims the preview without duplication');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'false','Reply completion automatically folds a previously expanded process');
  assert.equal(await page.$eval('#turn-live',node=>node.classList.contains('settled')),true);
  const completed=await page.$eval('#turn-live',node=>{
   const body=node.querySelector('.turn-live-steps'),panel=node.getBoundingClientRect(),rect=body?.getBoundingClientRect(),style=body&&getComputedStyle(body);
   return {height:panel.height,detailsVisible:!!(rect&&!body.hidden&&style.display!=='none'&&style.visibility!=='hidden'&&Math.min(rect.bottom,panel.bottom)>Math.max(rect.top,panel.top)+2)};
  });
  assert.ok(completed.height>=44&&completed.height<=96,'Completed execution becomes a compact, operable summary');
  assert.equal(completed.detailsVisible,false,'Completed execution details do not compete with the reply');
  assert.equal(await page.$eval('#messages',box=>Math.abs(box.scrollHeight-box.clientHeight-box.scrollTop)<2),true,'Completed reply is the only automatic jump');
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
  await page.screenshot({path:path.join(out,width+'-completed.png')});
  // Completion folds once. A later terminal frame, or polling the same state,
  // must respect someone explicitly reopening the completed execution.
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true','Completed execution can be reopened with the keyboard');
  await settleDisclosure();
  assert.ok(await page.$eval('#turn-live .turn-live-steps',node=>node.getBoundingClientRect().height>30),'Reopened execution has a readable details area');
  const terminal=[done,...tools,{bubbleId:'final-text',kind:'text',status:'completed',live:false,detail:final}];
  host.emitState();host.emitMirror(terminal);await wait(120);
  host.emitState();host.emitMirror(terminal);await wait(120);
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true','Repeated terminal state and mirror frames do not fold a manually reopened process');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node===document.activeElement),true,'Repeated terminal state and mirror frames preserve keyboard focus on the process summary');
  assert.ok(await page.$eval('#turn-live .turn-live-steps',node=>node.getBoundingClientRect().height>30),'Reopened details remain visible after terminal synchronization');
  host.messages.at(-1).body=final+'\n迟到补齐的正式回复内容。';host.emitState();await wait(100);
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'true','A late body revision in the same reply does not fold a manually reopened process');
  await page.focus('#turn-live .turn-live-head');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded')),'false','The completed summary can be folded again');
  // Switching sessions cancels unfinished work and keeps the new transcript clean.
  host.runtime('replying');host.emitState();
  const switching={bubbleId:'switching-live',kind:'text',status:'loading',live:true,detail:'正在输出'};
  host.emitMirror([switching]);await page.waitForSelector('#turn-live [data-step-id="switching-live"]');
  let switchingFull=switching.detail+'切换前尚未显示完的内容。'.repeat(80);
  host.emitMirror([{...switching,detail:switchingFull}]);
  await page.waitForSelector('#turn-live .is-typing');
  // A short visual viewport models a keyboard/landscape layout. Explicitly
  // viewing long execution must leave its heading and close control reachable.
  await page.setViewport({width,height:360,isMobile:true,hasTouch:true});
  await page.focus('#input');await page.type('#input','低高度下的后续问题');
  if(await page.$eval('#turn-live .turn-live-head',node=>node.getAttribute('aria-expanded'))==='true')await tap('#turn-live .turn-live-head');
  await tap('#turn-live .turn-live-head');
  assert.equal(await page.$eval('#turn-live',node=>node.classList.contains('expanded')),true,'Short-height check exercises the fully expanded process, not only the live preview');
  await page.focus('#input');
  await wait(100);
  await settleDisclosure();
  const lowHeight=await page.$eval('#messages',box=>{
   const panel=document.getElementById('turn-live'),head=panel.querySelector('.turn-live-head'),body=panel.querySelector('.turn-live-steps');
   const view=box.closest('.chat-thread').getBoundingClientRect(),p=panel.getBoundingClientRect(),h=head.getBoundingClientRect(),b=body.getBoundingClientRect();
   return {viewportHeight:view.height,panelHeight:p.height,visibleHeadHeight:Math.max(0,Math.min(h.bottom,view.bottom)-Math.max(h.top,view.top)),
    visibleBodyHeight:Math.max(0,Math.min(b.bottom,view.bottom)-Math.max(b.top,view.top)),bodyScrolls:body.scrollHeight>body.clientHeight,
    jumpHidden:document.getElementById('turn-jump').hidden,inputFocused:document.activeElement===document.getElementById('input')};
  });
  assert.equal(lowHeight.inputFocused,true,'Execution navigation does not dismiss the typing context in the short viewport fixture');
  assert.ok(lowHeight.panelHeight<=lowHeight.viewportHeight-6,'Expanded execution fits within the short chat viewport');
  assert.ok(lowHeight.visibleHeadHeight>=42,'The 44px summary/close control stays reachable at short height');
  assert.ok(lowHeight.visibleBodyHeight>=24&&lowHeight.bodyScrolls,'Long execution remains readable with its own scroll area');
  assert.equal(lowHeight.jumpHidden,true,'Viewing execution dismisses its overlay instead of covering long logs permanently');
  await page.screenshot({path:path.join(out,width+'-short-height.png')});
  await page.$eval('#input',node=>{node.value='';node.dispatchEvent(new Event('input',{bubbles:true}));});
  await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  switchingFull+='恢复大视口后继续输出。'.repeat(60);host.emitMirror([{...switching,detail:switchingFull}]);await page.waitForSelector('#turn-live .is-typing');
  await tap('#back-btn');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.other+'"]');
  await page.waitForSelector('#messages [data-msg-id="other-answer"]');await wait(500);
  assert.equal(await page.$eval('#turn-live',node=>node.hidden),true);
  assert.equal(await page.$$eval('#messages .msg',rows=>rows.length),1);
  await tap('#back-btn');await tap('#status-filter [data-status="all"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('#turn-live [data-step-id="switching-live"] .turn-step-stream');
  assert.equal(await page.$eval('#turn-live .turn-step-stream',node=>node.textContent),switchingFull,'Reentry displays the existing snapshot without replaying it');
  // Equal question text is still a different turn when the message ID changes.
  host.messages.push(host.message('same-question-next','user','检查项目并说明结果'));host.emitState();
  await page.waitForFunction(statusOnly);
  host.emitMirror([{...switching,detail:switchingFull}]);await wait(100);
  assert.equal(await page.evaluate(statusOnly),true,'A repeated question retains runtime controls without attaching the same-content old execution');
  const nextTurn={bubbleId:'next-user-live',kind:'think',status:'loading',live:true,detail:'新一轮的公开执行阶段'};host.emitMirror([nextTurn]);
  await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="next-user-live"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'same-question-next','New execution attaches below the new user message');
  // Sources with explicit user markers must use those boundaries: a late tool
  // ID belonging to the old marker cannot claim another equal-text question.
  const currentMarker={bubbleId:'marker-current',kind:'user',detail:'检查项目并说明结果'};
  host.emitMirror([currentMarker,nextTurn]);await wait(80);
  host.messages.push(host.message('same-question-third','user','检查项目并说明结果'));host.emitState();
  await page.waitForFunction(statusOnly);
  host.emitMirror([currentMarker,nextTurn,host.tool('old-marker-late','loading')]);await wait(100);
  assert.equal(await page.evaluate(statusOnly),true,'Runtime controls remain while an old marker and late tool cannot claim the next question');
  const nextMarker={bubbleId:'marker-next',kind:'user',detail:'检查项目并说明结果'},markedTurn={...nextTurn,bubbleId:'new-marker-live',detail:'明确属于新标记的执行阶段'};
  host.emitMirror([nextMarker,markedTurn]);await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="new-marker-live"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'same-question-third','A changed explicit user marker unlocks execution below its new question');
  // A newly synchronized user marker can arrive before any execution. It must
  // not borrow the old turn's nonempty hold buffer while the new turn is empty.
  host.messages.push(host.message('marker-only-question','user','新任务仅先同步标记'));host.emitState();
  await page.waitForFunction(statusOnly);
  const markerOnly={bubbleId:'marker-only-user',kind:'user',detail:'新任务仅先同步标记'};
  host.emitMirror([markerOnly]);await wait(100);
  assert.equal(await page.evaluate(statusOnly),true,'A marker with no steps shows only runtime controls, never the previous hold buffer');
  const markerOnlyTool=host.tool('marker-only-tool','loading');host.emitMirror([markerOnly,markerOnlyTool]);
  await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="marker-only-tool"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'marker-only-question','Execution appears only when the new marked turn receives its first tool');
  assert.equal(await page.$$eval('#turn-live [data-step-id="new-marker-live"]',rows=>rows.length),0,'The new marked turn does not retain old execution rows');
  // Once explicit markers have been observed, a cropped mirror window that
  // loses that marker must not fall back to guessing ownership from new IDs.
  host.messages.push(host.message('cropped-marker-question','user','镜像窗口暂时缺少标记'));host.emitState();
  await page.waitForFunction(statusOnly);
  host.emitMirror([markerOnlyTool,host.tool('old-late-markerless','loading')]);await wait(100);
  assert.equal(await page.evaluate(statusOnly),true,'A marker-aware source keeps only runtime controls for an unbound cropped window');
  host.emitState();host.emitMirror([markerOnlyTool,host.tool('old-late-markerless','loading')]);await wait(100);
  assert.equal(await page.evaluate(statusOnly),true,'Repeated cropped windows retain the marker boundary and do not reveal old execution');
  host.emitMirror([{bubbleId:'marker-after-crop',kind:'user',detail:'镜像窗口暂时缺少标记'},{...nextTurn,bubbleId:'after-crop-live'}]);
  await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="after-crop-live"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'cropped-marker-question','A later valid marker recovers execution ownership after the cropped window');
  // Mirror delivery can overtake the transcript: hold the fresh marker until
  // the new equal-text user message receives its distinct transcript ID.
  const earlyMarker={bubbleId:'marker-before-user',kind:'user',detail:'镜像窗口暂时缺少标记'},earlyStep={...nextTurn,bubbleId:'before-user-live',detail:'比提问记录先到的公开执行阶段'};
  host.emitMirror([earlyMarker,earlyStep]);await wait(100);
  host.messages.push(host.message('marker-before-user-question','user','镜像窗口暂时缺少标记'));host.emitState();
  await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="before-user-live"]');
  assert.equal(await page.$eval('#turn-live',node=>node.dataset.msgKey.replace(/^turn:[^:]*:/,'')),'marker-before-user-question','A marker that arrived first is consumed when its new equal-text user message arrives');
  host.emitMirror([earlyMarker,earlyStep]);await wait(100);
  assert.equal(await page.$eval('#turn-live',node=>!node.hidden&&node.dataset.msgKey.endsWith(':marker-before-user-question')),true,'Repeating the early marker keeps the recovered ownership stable');
  // Older clients can omit message IDs; the indexed transcript key still
  // identifies a separate question and the process remains immediately after it.
  host.messages.push({role:'user',body:'没有消息ID的提问',ts:Date.now()});host.emitState();
  host.emitMirror([{bubbleId:'marker-idless',kind:'user',detail:'没有消息ID的提问'},{...markedTurn,bubbleId:'idless-user-live'}]);
  await page.waitForSelector('#turn-live:not([hidden]) [data-step-id="idless-user-live"]');
  assert.equal(await page.$eval('#turn-live',(node,index)=>{
   const user=document.querySelector('#messages .msg-user[data-msg-key="'+node.dataset.msgKey.replace(/^turn:[^:]*:/,'')+'"]');
   return user?.classList.contains('msg-user')&&user.dataset.msgKey.startsWith('i'+index+':user:')&&user.textContent.includes('没有消息ID的提问');
  },host.messages.length-1),true,'An ID-less user message owns the process through its indexed transcript key');
  results.push({width,revealFrames:samples.length,distinctPrefixes:new Set(samples.map(row=>row.text)).size,anchorDrift:Math.abs(after-before.y),contrast,lowHeight});
  await page.close();console.log('PASS: '+width+'px inline streaming, graphemes, stable nodes, corrections, reduced motion, completion/dedup and session isolation');
 }
 assert.deepEqual(host.errors,[]);
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
 host.releaseViews();host.releaseSends();host.releaseImages();if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();
 await new Promise(resolve=>host.server.close(resolve));fs.mkdirSync(out,{recursive:true});fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({ok:!process.exitCode,results,errors:host.errors},null,2));
});
