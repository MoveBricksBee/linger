'use strict';
const fs=require('node:fs'),path=require('node:path'),http=require('node:http'),assert=require('node:assert/strict'),vm=require('node:vm');
const cp=require('node:child_process'),spawn=cp.spawn;
cp.spawn=(command,args,options)=>spawn(command,args,{...options,windowsHide:true});require('node:module').syncBuiltinESMExports();
const runtime=require('./decision-test-runtime.cjs'),puppeteer=runtime.puppeteer();
const out=path.resolve(__dirname,'../.linger-recon/chatgpt-resume');fs.mkdirSync(out,{recursive:true});
const shared=fs.readFileSync(path.resolve(__dirname,'../frontend/assets/linger-chatgpt-resume.js'),'utf8');
const context=vm.createContext({});vm.runInContext(shared,context);
const marker={id:'pause-1',threadId:'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee',userMessageId:'resume-user',phase:'paused'};
const session=id=>({id,platform:'chatgpt',title:'修复完成后继续整理项目',workspace:'C:/projects/resume',workspace_source:'authoritative',
  chatgptThreadId:marker.threadId,chatgptPausedTurn:{...marker},messages:[{id:'resume-user',role:'user',body:'检查项目并完成剩余任务',ts:Date.now()-10000}]});
for(const ctx of [{session:{id:'no-marker'}},{session:session('s'),status:'replying'},{session:session('s'),status:'waitingUser'},
  {session:session('s'),blocked:true},{session:{...session('s'),messages:[{id:'new-user',role:'user'}]}},
  {session:{...session('s'),chatgptPausedTurn:{...marker,phase:'resumed'}}}])assert.equal(context.lingerChatgptResume.view(ctx),null);
assert.ok(context.lingerChatgptResume.view({session:session('s')}));
const quotaSession=id=>{
  const row=session(id);
  row.chatgptTransport='silent';
  row.chatgptPausedTurn={...marker,id:'quota-pause',reason:'usageLimitExceeded',turnId:'original-turn',warningId:'warning'};
  row.messages.push({role:'assistant',id:'warning',ts:Date.now(),body:'⚠️ 本轮已结束：You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits or try again at 10:46 PM.。未自动重发。'});
  return row;
};
const paused=quotaSession('s');
assert.ok(context.lingerChatgptResume.view({session:paused})?.quota);
for(const row of [{...session('s'),chatgptTransport:'silent'},{...paused,chatgptTransport:'desktop'},
  {...paused,chatgptThreadId:'different'},{...paused,chatgptPausedTurn:null},
  {...paused,messages:[...paused.messages,{role:'assistant',id:'done'}]}]){
  assert.equal(context.lingerChatgptResume.view({session:row}),null);
}
const source=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8').replace(/^const puppeteer = require\([^\n]+\);\r?\n/m,'');
const {server:desktopServer}=new Function('require','__dirname',source.slice(0,source.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
let files,browser,phoneRelease,phoneCalls=[],phoneSession=session('chatgpt-resume-phone'),phoneStatus='';const streams=new Set(),errors=[],badAssets=[];
const phoneFrame=view=>({sessions:[phoneSession],viewSessionId:view,activeSession:view?phoneSession:null,bridgeConnected:true,chatgptPortUp:true,
  waitSnapshot:{front:null,pendingWaits:[],sessionFronts:{},sessionQueueCounts:{},sessionRuntimeStatuses:phoneStatus?{[phoneSession.id]:{status:phoneStatus}}:{}},
  busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},composerLive:{},outbox:[],outboxCounts:{},ts:Date.now()});
const phoneServer=http.createServer(async(req,res)=>{
  try {const url=new URL(req.url,'http://fixture');let raw='';for await(const part of req)raw+=part;
    const q=raw?JSON.parse(raw):{},route=url.pathname,json=(value,status=200)=>{res.writeHead(status,{'content-type':'application/json'});res.end(JSON.stringify(value));};
    if(route==='/api/connection')return json({ok:true,workspaceId:'resume-fixture',userId:'fixture-user',generation:1,capabilities:['workspace-guard-v1']});
    if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});streams.add(res);res.on('close',()=>streams.delete(res));return res.write('event: state\ndata: '+JSON.stringify(phoneFrame())+'\n\n');}
    if(route==='/api/state')return json(phoneFrame(url.searchParams.get('view')));
    if(route==='/api/view')return json({ok:true,frame:phoneFrame(q.sessionId)});
    if(route==='/api/chatgpt/resume'){phoneCalls.push(q);return await new Promise(resolve=>{phoneRelease=(value)=>{phoneRelease=null;json(value,value.deliveryRejected?409:200);resolve();};});}
    if(route==='/api/session-model')return json({ok:true,engine:'chatgpt',model:'fixture',models:[],params:[]});
    if(route.startsWith('/api/mirror/'))return json({composerId:phoneSession.id,steps:[],order:[],totalSteps:0,cursor:0,reset:true,sourceGeneration:'resume'});
    if(route.startsWith('/api/'))return json({ok:true,commands:[],clients:[],steps:[]});
    const file=files.get(route==='/'?'/index.html':route);if(!file){res.statusCode=404;return res.end();}
    res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':file.endsWith('.woff2')?'font/woff2':file.endsWith('.png')?'image/png':'text/html');res.end(fs.readFileSync(file));
  }catch(e){if(!res.destroyed){res.statusCode=500;res.end(JSON.stringify({error:e.message}));}}
});
const poll=async(fn)=>{const deadline=Date.now()+10000;while(!fn()){if(Date.now()>deadline)throw Error('Fixture request timeout');await new Promise(r=>setTimeout(r,10));}};
const emitPhone=()=>{for(const stream of streams)stream.write('event: state\ndata: '+JSON.stringify(phoneFrame(phoneSession.id))+'\n\n');};
const selector='.linger-task-resume__action';
(async()=>{
  const {phoneSourceFiles}=await import(require('node:url').pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href);files=phoneSourceFiles();
  await Promise.all([new Promise(r=>desktopServer.listen(0,'127.0.0.1',r)),new Promise(r=>phoneServer.listen(0,'127.0.0.1',r))]);
  browser=await puppeteer.launch({executablePath:runtime.browserPath(),headless:true});
  fs.writeFileSync(path.join(out,'browser-process.json'),JSON.stringify({pid:browser.process().pid,argv:browser.process().spawnargs}));
  const desktop=await browser.newPage();desktop.on('pageerror',e=>errors.push('PC: '+e.message));
  await desktop.evaluateOnNewDocument(()=>{let api;Object.defineProperty(window,'lingerChatgptResume',{get:()=>api,set:value=>{api=value;const create=api.create;api.create=options=>{window.__resumeContext=options.getContext;return create(options);};}});});
  desktop.on('response',r=>{if(r.status()>=400&&/\.(js|css|woff2)$/.test(new URL(r.url()).pathname))badAssets.push(r.url());});
  await desktop.setViewport({width:1280,height:820});await desktop.goto('http://127.0.0.1:'+desktopServer.address().port,{waitUntil:'networkidle2'});
  await desktop.evaluate(s=>{
    const state=window.__responses.get_state;state.sessions=[s];state.activeSessionId=s.id;
    state.waitSnapshot={front:null,pendingWaits:[],sessionFronts:{},sessionQueueCounts:{},sessionRuntimeStatuses:{}};
    window.__resumeCalls=[];const invoke=window.__TAURI_INTERNALS__.invoke;
    window.__TAURI_INTERNALS__.invoke=(cmd,args)=>cmd==='resume_chatgpt_task'?(window.__resumeCalls.push(args),new Promise(resolve=>window.__resumeRelease=resolve)):invoke(cmd,args);
    window.__emitState();
  },session('chatgpt-scroll'));
  await desktop.waitForSelector(selector,{visible:true,timeout:7000}).catch(async error=>{
    console.error(JSON.stringify(await desktop.evaluate(()=>{
      const composer=document.querySelector('.linger-ui-composer'),component=composer?.__vueParentComponent;
      const pinia=Reflect.ownKeys(component?.appContext?.provides||{}).map(k=>component.appContext.provides[k]).find(v=>v?._s instanceof Map);
      return {context:window.__resumeContext?.(),host:document.querySelector('.linger-task-resume-host')?.outerHTML,props:component?.props,
        fixture:lingerChatgptResume.view({session:__responses.get_state.sessions[0]}),
        stores:pinia&&Array.from(pinia._s,([key,v])=>({key,id:v.active_session_id,statuses:v.session_runtime_statuses,sessions:v.sessions?.map(s=>({id:s.id,marker:s.chatgptPausedTurn}))})),calls:__calls.slice(-8)};
    }),null,2));throw error;
  });
  await desktop.type('.linger-ui-composer__editable','电脑端草稿保留');
  await desktop.screenshot({path:path.join(out,'desktop-paused.png')});
  await desktop.focus(selector);await desktop.keyboard.press('Enter');
  await desktop.waitForFunction(()=>window.__resumeCalls.length===1);
  assert.equal(await desktop.$eval(selector,n=>n.disabled),true);
  await desktop.$eval(selector,n=>{n.click();n.click();});assert.equal(await desktop.evaluate(()=>__resumeCalls.length),1);
  await desktop.evaluate(()=>__resumeRelease({ok:true,pending:true,deliveryUnknown:true}));
  await desktop.waitForFunction(()=>document.querySelector('.linger-task-resume__action')?.textContent==='核对状态');
  await desktop.click(selector);await desktop.waitForFunction(()=>__resumeCalls.length===2);assert.equal(await desktop.evaluate(()=>__resumeCalls[1].checkOnly),true);
  await desktop.evaluate(()=>__resumeRelease({ok:true,ready:true}));
  await desktop.waitForFunction(()=>document.querySelector('.linger-task-resume__action')?.textContent==='重试');
  await desktop.screenshot({path:path.join(out,'desktop-retry.png')});
  await desktop.click(selector);await desktop.waitForFunction(()=>__resumeCalls.length===3);
  await desktop.evaluate(()=>__resumeRelease({ok:true,resumed:true}));
  await desktop.waitForFunction(()=>document.querySelector('.linger-task-resume-host').hidden);
  assert.ok(await desktop.$eval('.linger-ui-composer__editable',n=>n.textContent.includes('电脑端草稿保留')));
  assert.equal(await desktop.evaluate(()=>__resumeCalls[0].sessionId),'chatgpt-scroll');
  assert.equal(await desktop.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),0);
  const switchResult=await desktop.evaluate(async()=>{
    const root=document.createElement('div');document.body.append(root);
    const base=__responses.get_state.sessions[0];let ctx={session:base},release;
    const control=lingerChatgptResume.create({getContext:()=>ctx,request:()=>new Promise(r=>release=r)});
    control.update(root);root.querySelector('button').click();await Promise.resolve();
    ctx={session:{...base,id:'another-chat',chatgptPausedTurn:{...base.chatgptPausedTurn,id:'another-pause'}}};control.update(root);
    release({ok:true,resumed:true});await new Promise(r=>setTimeout(r,0));
    const visible=!root.hidden&&root.querySelector('button')?.textContent==='继续任务';control.dispose();root.remove();return visible;
  });assert.equal(switchResult,true,'Late success belongs only to the original session');
  const timeoutResult=await desktop.evaluate(async()=>{
    const root=document.createElement('div');document.body.append(root);let checks=[];
    const ctx={session:__responses.get_state.sessions[0]};
    const control=lingerChatgptResume.create({getContext:()=>ctx,timeoutMs:25,
      request:args=>{checks.push(args.checkOnly);return args.checkOnly?Promise.resolve({ok:true,ready:true}):new Promise(()=>{});}});
    control.update(root);root.querySelector('button').click();await new Promise(r=>setTimeout(r,50));
    const unknown=root.querySelector('button').textContent==='核对状态';root.querySelector('button').click();await new Promise(r=>setTimeout(r,0));
    const result={unknown,checks,ready:root.querySelector('button').textContent==='重试'};control.dispose();root.remove();return result;
  });assert.deepEqual(timeoutResult,{unknown:true,checks:[false,true],ready:true});
  const staleFrameResult=await desktop.evaluate(async()=>{
    const root=document.createElement('div');document.body.append(root);
    const base=__responses.get_state.sessions[0],ctx={session:{...base,chatgptPausedTurn:{...base.chatgptPausedTurn,phase:'unknown'}}};let calls=[];
    const control=lingerChatgptResume.create({getContext:()=>ctx,request:args=>{calls.push(args.checkOnly);return Promise.resolve(args.checkOnly?{ok:true,ready:true}:{ok:true,resumed:true});}});
    control.update(root);const note=root.querySelector('[role=status]'),observer=new MutationObserver(()=>{});observer.observe(note,{childList:true,subtree:true});
    control.update(root);control.update(root);const stable=observer.takeRecords().length===0;observer.disconnect();
    root.querySelector('button').click();await new Promise(r=>setTimeout(r,0));
    const canRetry=root.querySelector('button').textContent==='重试';root.querySelector('button').click();await new Promise(r=>setTimeout(r,0));
    const hidden=root.hidden;control.dispose();root.remove();return {stable,canRetry,hidden,calls};
  });assert.deepEqual(staleFrameResult,{stable:true,canRetry:true,hidden:true,calls:[true,false]});

  await desktop.evaluate(s=>{__responses.get_state.sessions=[s];__emitState();},quotaSession('chatgpt-scroll'));
  await desktop.waitForFunction(()=>document.querySelector('.linger-task-resume strong')?.textContent.includes('额度不足'));
  assert.equal(await desktop.evaluate(()=>__resumeCalls.length),3,'No automatic resume');
  assert.match(await desktop.$eval('.linger-task-resume__note',n=>n.textContent),/仍使用原账号.*未自动重发/);
  await desktop.screenshot({path:path.join(out,'desktop-quota.png')});
  await desktop.click(selector);await desktop.waitForFunction(()=>__resumeCalls.length===4);
  assert.deepEqual(await desktop.evaluate(()=>__resumeCalls[3]),{sessionId:'chatgpt-scroll',pauseId:'quota-pause',checkOnly:false});
  await desktop.evaluate(()=>__resumeRelease({ok:true,resumed:true}));
  await desktop.waitForFunction(()=>document.querySelector('.linger-task-resume-host').hidden);
  assert.ok(await desktop.$eval('.linger-ui-composer__editable',n=>n.textContent.includes('电脑端草稿保留')));

  const phone=await browser.newPage();phone.on('pageerror',e=>errors.push('phone: '+e.message));
  phone.on('response',r=>{if(r.status()>=400&&/\.(js|css|woff2)$/.test(new URL(r.url()).pathname))badAssets.push(r.url());});
  await phone.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await phone.evaluateOnNewDocument(()=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','resume-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt'));
  await phone.goto('http://127.0.0.1:'+phoneServer.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  await phone.waitForSelector('.session-item[data-session-id="'+phoneSession.id+'"]');await phone.$eval('.session-item[data-session-id="'+phoneSession.id+'"]',n=>n.click());
  await phone.waitForSelector('#task-resume '+selector,{visible:true});await phone.type('#input','手机草稿保留');
  for(const width of [320,390,430]){
    await phone.setViewport({width,height:844,isMobile:true,hasTouch:true});
    assert.ok(await phone.$eval(selector,n=>n.getBoundingClientRect().height>=44));
    assert.equal(await phone.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
  }
  const buttonContrast=()=>phone.$eval(selector,button=>{
    const canvas=document.createElement('canvas'),ctx=canvas.getContext('2d');canvas.width=canvas.height=1;
    const luminance=color=>{ctx.clearRect(0,0,1,1);ctx.fillStyle=color;ctx.fillRect(0,0,1,1);const p=ctx.getImageData(0,0,1,1).data;
      const rgb=Array.from(p).slice(0,3).map(v=>v/255).map(v=>v<=.04045?v/12.92:((v+.055)/1.055)**2.4);return rgb[0]*.2126+rgb[1]*.7152+rgb[2]*.0722;};
    const css=getComputedStyle(button),a=luminance(css.color),b=luminance(css.backgroundColor);return (Math.max(a,b)+.05)/(Math.min(a,b)+.05);
  });
  const contrast=await buttonContrast();assert.ok(contrast>=4.5,'Button text contrast meets WCAG AA');
  await phone.screenshot({path:path.join(out,'phone-paused.png')});
  await phone.$eval(selector,n=>{n.click();n.click();});await poll(()=>phoneCalls.length===1);
  assert.equal(await phone.$eval(selector,n=>n.disabled),true);
  phoneRelease({ok:false,deliveryRejected:true,error:'客户端暂时繁忙，请稍后重试'});
  await phone.waitForFunction(()=>document.querySelector('.linger-task-resume__action')?.textContent==='重试');
  await phone.screenshot({path:path.join(out,'phone-error.png')});
  await phone.$eval(selector,n=>n.click());await poll(()=>phoneCalls.length===2);assert.equal(phoneCalls[1].checkOnly,false);
  phoneRelease({ok:true,pending:true,deliveryUnknown:true});
  await phone.waitForFunction(()=>document.querySelector('.linger-task-resume__action')?.textContent==='核对状态');
  await phone.$eval(selector,n=>n.click());await poll(()=>phoneCalls.length===3);assert.equal(phoneCalls[2].checkOnly,true);
  phoneRelease({ok:true,resumed:true});await phone.waitForFunction(()=>document.getElementById('task-resume').hidden);
  assert.equal(await phone.$eval('#input',n=>n.value),'手机草稿保留');
  phoneSession={...phoneSession,chatgptPausedTurn:{...marker,id:'pause-after-reload',phase:'unknown'}};emitPhone();
  await phone.waitForSelector('#task-resume '+selector,{visible:true});
  assert.equal(await phone.$eval(selector,n=>n.textContent),'核对状态');
  phoneStatus='replying';emitPhone();await phone.waitForFunction(()=>document.getElementById('task-resume').hidden);
  await phone.evaluate(()=>lingerMobileAppearance.selectPalette('mulberry'));
  phoneStatus='';phoneSession=quotaSession(phoneSession.id);emitPhone();
  await phone.waitForSelector('#task-resume '+selector,{visible:true});
  assert.equal(await phone.$eval(selector,n=>n.textContent),'继续任务');
  assert.equal(phoneCalls.length,3,'No automatic retry after a quota failure');
  assert.match(await phone.$eval('#task-resume [role=status]',n=>n.textContent),/仍使用原账号.*未自动重发/);
  assert.ok(await buttonContrast()>=4.5,'Quota button text has sufficient contrast in the dark mulberry theme');
  for (const width of [320,390,430]) {
    await phone.setViewport({width,height:844,isMobile:true,hasTouch:true});
    assert.ok(await phone.$eval(selector,n=>n.getBoundingClientRect().height>=44 && n.getBoundingClientRect().right<=innerWidth));
    assert.equal(await phone.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1),false);
    await phone.screenshot({path:path.join(out,'phone-quota-'+width+'.png')});
  }
  await phone.$eval(selector,n=>{n.click();n.click();});await poll(()=>phoneCalls.length===4);
  assert.equal(phoneCalls[3].pauseId,'quota-pause');
  assert.equal(await phone.$eval(selector,n=>n.disabled),true);
  phoneRelease({ok:false,deliveryRejected:true,error:'当前会话的额度尚未恢复，请在恢复后继续'});
  await phone.waitForFunction(()=>document.querySelector('#task-resume [role=status]')?.textContent.includes('尚未恢复'));
  assert.equal(await phone.$eval(selector,n=>n.textContent),'继续任务');
  await phone.tap(selector);await poll(()=>phoneCalls.length===5);
  assert.deepEqual(phoneCalls[4],phoneCalls[3]);
  phoneRelease({ok:true,resumed:true});await phone.waitForFunction(()=>document.getElementById('task-resume').hidden);
  assert.equal(await phone.$eval('#input',n=>n.value),'手机草稿保留');
  assert.deepEqual(errors,[]);assert.deepEqual(badAssets,[]);
  const report={ok:true,desktopRequests:await desktop.evaluate(()=>__resumeCalls),phoneRequests:phoneCalls,
    widths:[320,390,430],contrast,checks:['pause-only','keyboard','busy/double-click','unknown/check-only','retry','accepted/hide','drafts-preserved','reload','running/hide','late-session','timeout/check-only','AA-contrast','assets','quota/desktop','quota/mobile-retry'],promptsSent:0};
  fs.writeFileSync(path.join(out,'ui-result.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
})().catch(e=>{console.error(e.stack);console.error({errors,badAssets});process.exitCode=1;}).finally(async()=>{
  phoneRelease?.({ok:false,deliveryRejected:true,error:'fixture closed'});for(const stream of streams)stream.destroy();
  if(browser)await browser.close();desktopServer.closeAllConnections?.();phoneServer.closeAllConnections?.();
  await Promise.all([new Promise(r=>desktopServer.close(r)),new Promise(r=>phoneServer.close(r))]);
});
