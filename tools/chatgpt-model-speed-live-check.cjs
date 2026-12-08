// Compare phone settings with the running client's picker; optionally exercise
// a reversible phone speed/effort change on an idle, exactly bound conversation.
// No prompts are submitted. Original picker settings and navigation are restored.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
async function evaluate(expression) {
  const port=Number(process.env.LINGER_CHATGPT_CDP_PORT)||9334;
  let target;
  for(const origin of ['http://[::1]:'+port,'http://127.0.0.1:'+port]) {
    try {
      const targets=await(await fetch(origin+'/json/list',{signal:AbortSignal.timeout(2000)})).json();
      target=targets.find(t=>t.type==='page'&&t.url==='app://-/index.html');
      if(target){const address=new URL(target.webSocketDebuggerUrl);address.hostname=new URL(origin).hostname;target={...target,webSocketDebuggerUrl:address.href};break;}
    } catch {}
  }
  assert.ok(target,'An already running client debug endpoint is available');
  return new Promise((resolve,reject)=>{
    const socket=new WebSocket(target.webSocketDebuggerUrl);
    const timer=setTimeout(()=>{socket.close();reject(Error('Client CDP timeout'));},15000);
    socket.addEventListener('open',()=>socket.send(JSON.stringify({id:1,method:'Runtime.evaluate',params:{expression,awaitPromise:true,returnByValue:true}})));
    socket.addEventListener('error',()=>{clearTimeout(timer);reject(Error('Client CDP connection failed'));});
    socket.addEventListener('message',event=>{
      const message=JSON.parse(event.data);if(message.id!==1)return;
      clearTimeout(timer);socket.close();
      if(message.error||message.result.exceptionDetails)reject(Error(JSON.stringify(message.error||message.result.exceptionDetails)));
      else resolve(message.result.result.value);
    });
  });
}

function clientSnapshot() {
  const visible = n => n.getBoundingClientRect().width > 0 && !n.closest('[inert],[aria-hidden="true"],[data-app-shell-active-page="false"]');
  const threadOf = n => {
    if (!n) return '';
    let f = n[Object.keys(n).find(k => k.startsWith('__reactFiber'))];
    for (let d=0; f && d<16; d++, f=f.return) {
      if (typeof f.memoizedProps?.conversationId === 'string') return f.memoizedProps.conversationId;
    }
    return '';
  };
  const selected = Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-selected="true"]')).find(visible);
  const trigger = Array.from(document.querySelectorAll('[data-codex-intelligence-trigger]')).find(visible);
  if (!trigger) return { ok:false, reason:'no-picker' };
  let f=trigger[Object.keys(trigger).find(k=>k.startsWith('__reactFiber'))], catalog, controls;
  for(let d=0;f&&d<40;d++,f=f.return) {
    const p=f.memoizedProps;
    if(Array.isArray(p?.models)&&Array.isArray(p?.modelOptions)) catalog=p;
    if(Array.isArray(p?.powerSelections)&&typeof p.onSelectPower==='function') controls=p;
  }
  if(!catalog||!controls) return {ok:false,reason:'no-picker-props'};
  const pages=Array.from(document.querySelectorAll('[data-codex-history-swipe-page],main')).filter(visible);
  const main=pages.find(n=>n.hasAttribute('data-codex-history-swipe-page'))||pages[0];
  const activeStops=Array.from(main?.querySelectorAll('button')||[]).filter(n=>visible(n)&&!n.disabled&&/^(停止|stop|停止生成|停止回复|stop generating|stop response)$/i.test(String(n.getAttribute('aria-label')||n.getAttribute('title')||n.innerText||'').trim())).length;
  return {ok:true,threadId:threadOf(selected),localThread:selected?.getAttribute('data-app-action-sidebar-thread-id')||'',
    model:controls.isExplicitModelSelection===false?'default':catalog.model,
    effort:catalog.reasoningEffort||'',serviceTier:controls.selectedServiceTier??'standard',
    speeds:(controls.serviceTierOptions||[]).map(o=>({value:o.value??'standard',speedMultiplier:o.speedMultiplier,disabled:!!o.disabled})),
    threads:Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-id]')).filter(visible).map(n=>({threadId:threadOf(n),local:n.getAttribute('data-app-action-sidebar-thread-id')})),
    activeStops,draftLengths:Array.from(document.querySelectorAll('[contenteditable="true"],textarea')).filter(visible).map(n=>String(n.value??n.textContent??'').trim().length)};
}
const snapshot=()=>evaluate('('+clientSnapshot.toString()+')()');
const delay=ms=>new Promise(resolve=>setTimeout(resolve,ms));
async function until(check,message) {
  for(let i=0;i<60;i++){if(await check())return;await delay(100);}
  throw Error(message);
}
async function navigate(thread) {
  const clicked=await evaluate(`(() => {
    const id=${JSON.stringify(thread)};
    const rows=Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-id]'));
    const row=rows.find(n=>{
      let f=n[Object.keys(n).find(k=>k.startsWith('__reactFiber'))];
      for(let d=0;f&&d<16;d++,f=f.return) if(f.memoizedProps?.conversationId===id)return true;
      return n.getAttribute('data-app-action-sidebar-thread-id')===id;
    });
    if(!row)return false;row.click();return true;
  })()`);
  assert.ok(clicked,'Exact target exists in client sidebar');
  await until(async()=> (await snapshot()).threadId===thread,'Exact target did not become active');
}

module.exports={evaluate,snapshot,navigate};
if(require.main===module)(async()=>{
  const data=path.join(process.env.APPDATA,'com.linger.app');
  const settings=JSON.parse(fs.readFileSync(path.join(data,'settings.json'),'utf8'));
  const origin='http://127.0.0.1:'+settings.mobileSyncPort;
  const auth=encodeURIComponent(settings.mobileSyncToken);
  const api=async(endpoint,body)=>{
    const response=await fetch(origin+endpoint+(endpoint.includes('?')?'&':'?')+'k='+auth,{
      method:body?'POST':'GET',headers:body?{'Content-Type':'application/json'}:undefined,
      body:body?JSON.stringify(body):undefined,signal:AbortSignal.timeout(30000)});
    const value=await response.json();
    assert.ok(response.ok && value.ok!==false, 'API failed: '+response.status+' '+(value.error||endpoint));
    return value;
  };
  const compareSpeeds=(phone,client)=>{
    assert.equal(phone.model,client.model,'Phone reports actual model');
    assert.equal(phone.effort,client.effort,'Phone reports actual effort');
    assert.equal(phone.serviceTier,client.serviceTier,'Phone reports actual speed tier');
    const row=phone.models.find(m=>m.id===client.model);
    assert.ok(row,'Current client model is in catalog');
    const values=row.params?.find(p=>p.id==='serviceTier')?.values||[];
    for(const option of client.speeds.filter(o=>!o.disabled&&o.speedMultiplier)) {
      const actual=values.find(v=>v.value===option.value);
      assert.ok(actual,'Available speed tier is shown');
      assert.ok(actual.label.includes(String(option.speedMultiplier)+'x'),'Phone speed label uses the real picker multiplier');
    }
  };
  let initial,catalog;
  for(let attempt=0;attempt<4;attempt++) {
    const before=await snapshot();
    assert.ok(before.ok,'Actual client picker is available');
    catalog=await api('/api/chatgpt/models');
    initial=await snapshot();
    if(JSON.stringify([before.threadId,before.model,before.effort,before.serviceTier])===JSON.stringify([initial.threadId,initial.model,initial.effort,initial.serviceTier]))break;
    if(attempt===3)throw Error('Client selection is changing during inspection');
  }
  compareSpeeds(catalog,initial);
  const sid=process.argv[2];
  if(sid==='--list') {
    const stored=JSON.parse(fs.readFileSync(path.join(data,'sessions.json'),'utf8')).sessions;
    const state=await api('/api/state');
    console.log(JSON.stringify({ok:true,selectedThread:initial.threadId,selectedLocal:initial.localThread,draftLengths:initial.draftLengths,threads:initial.threads.map(t=>{const s=stored.find(s=>s.platform==='chatgpt'&&s.chatgptThreadId===t.threadId);return {...t,sessionId:s?.id,status:state.waitSnapshot?.sessionRuntimeStatuses?.[s?.id]?.status,pending:!!s?.chatgptPendingModelOptions};})},null,2));
    return;
  }
  if(!sid){console.log(JSON.stringify({ok:true,readOnly:true,model:catalog.model,effort:catalog.effort,serviceTier:catalog.serviceTier,speedSource:'actual-client-picker',promptsSent:0}));return;}
  const sessions=JSON.parse(fs.readFileSync(path.join(data,'sessions.json'),'utf8')).sessions;
  const session=sessions.find(s=>s.id===sid&&s.platform==='chatgpt');
  assert.ok(session?.chatgptThreadId,'Target session has an exact client thread');
  const state=await api('/api/state');
  assert.notEqual(state.waitSnapshot?.sessionRuntimeStatuses?.[sid]?.status,'replying','Test target must be idle');
  assert.ok(initial.draftLengths.every(n=>n===0),'Do not navigate away from an unsent draft');
  let before,browser,changed=false,report;
  const errors=[],sends=[],responses=[];
  try {
    await navigate(session.chatgptThreadId);
    before=await snapshot();
    assert.ok(before.model!=='default','Use an explicit model to verify effort and speed');
    compareSpeeds(await api('/api/session-model?sessionId='+encodeURIComponent(sid)),before);
    browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
    const page=await browser.newPage();
    await page.setViewport({width:390,height:844,isMobile:true});
    page.on('pageerror',e=>errors.push(e.message));
    page.on('request',r=>{if(r.method()==='POST'&&['/api/reply','/api/chatgpt/create'].includes(new URL(r.url()).pathname))sends.push(true);});
    page.on('response',r=>{if(r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/session-model')responses.push(r);});
    await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
    await page.goto(origin+'/#k='+auth,{waitUntil:'domcontentloaded',timeout:30000});
    await page.waitForFunction(id=>Array.from(document.querySelectorAll('.session-item')).some(n=>n.dataset.sessionId===id),{timeout:30000},sid);
    await page.$$eval('.session-item',(rows,id)=>rows.find(n=>n.dataset.sessionId===id).click(),sid);
    await page.waitForSelector('#model-peek:not([hidden])');
    await page.$eval('#model-peek',n=>n.click());
    await page.waitForSelector('#session-model-body [data-param="serviceTier"]');
    const chosen=before.serviceTier==='priority'?'standard':'priority';
    const selector='#session-model-body [data-param="serviceTier"][data-value="'+chosen+'"]';
    await page.waitForFunction(s=>!!document.querySelector(s)&&!document.querySelector(s).disabled,{},selector);
    changed=true;
    await page.$eval(selector,n=>n.click());
    await until(async()=>responses.length>0,'No phone settings POST');
    const result=await responses[0].json();
    assert.ok(responses[0].ok()&&result.ok!==false,'Phone speed change succeeded');
    assert.equal(result.applied,true,'Backend confirmed actual picker application: '+(result.pendingReason||'')+' '+(result.note||''));
    assert.equal((await snapshot()).serviceTier,chosen,'Phone change reached real client before any prompt');
    assert.equal((await snapshot()).threadId,session.chatgptThreadId,'Change stayed on exact target');
    compareSpeeds(await api('/api/session-model?sessionId='+encodeURIComponent(sid)),await snapshot());
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('#session-model-body [data-effort]')).some(n=>!n.disabled));
    const changedEffort=await page.$$eval('#session-model-body [data-effort]',(buttons,original)=>buttons.find(n=>!n.disabled&&n.dataset.effort!==original)?.dataset.effort,before.effort);
    assert.ok(changedEffort,'An alternative reasoning effort is available');
    await page.$eval('#session-model-body [data-effort="'+changedEffort+'"]',n=>n.click());
    await until(async()=>responses.length>1,'No phone effort settings POST');
    const effortResult=await responses[1].json();
    assert.equal(effortResult.applied,true,'Backend confirmed reasoning effort application');
    assert.equal((await snapshot()).effort,changedEffort,'Phone effort change reached real client');
    compareSpeeds(await api('/api/session-model?sessionId='+encodeURIComponent(sid)),await snapshot());
    await page.$eval('#session-model-close',n=>n.click());
    await page.$eval('#model-peek',n=>n.click());
    await page.waitForFunction(s=>document.querySelector(s)?.classList.contains('on'),{},selector);
    const note=await page.$eval('#session-model-note',n=>n.textContent);
    assert.ok(!/下一次发送时应用/.test(note),'Applied setting is not shown as pending');
    assert.deepEqual(errors,[]);assert.deepEqual(sends,[]);
    report={ok:true,phoneToActualClient:true,sessionId:sid,model:before.model,from:before.serviceTier,to:chosen,effortFrom:before.effort,effortTo:changedEffort,applied:true,reopenVerified:true,pageErrors:errors.length,promptsSent:sends.length};
  } finally {
    if(browser)await browser.close();
    if(changed&&before){
      let restored;
      for(let attempt=0;attempt<3;attempt++) {
        if((await snapshot()).threadId!==session.chatgptThreadId)await navigate(session.chatgptThreadId);
        restored=await api('/api/session-model',{sessionId:sid,model:before.model,effort:before.effort,modelParams:[{id:'serviceTier',value:before.serviceTier}]});
        if(restored.applied)break;
        await delay(250);
      }
      assert.equal(restored.applied,true,'Original settings restored in real picker: '+(restored.pendingReason||''));
      const after=await snapshot();
      assert.deepEqual([after.model,after.effort,after.serviceTier],[before.model,before.effort,before.serviceTier],'Original picker settings restored');
    }
    if((await snapshot()).threadId===session.chatgptThreadId) {
      if(initial.threadId)await navigate(initial.threadId);
      else await evaluate(`(() => {
        const label=n=>String(n.getAttribute('aria-label')||n.getAttribute('title')||n.innerText||'').trim();
        const button=Array.from(document.querySelectorAll('button,a,[role="button"]')).find(n=>n.getBoundingClientRect().width>0&&/^(新聊天|新建聊天|新对话|新建对话|new chat|new conversation)$/i.test(label(n)));
        if(!button)throw Error('Cannot restore original home navigation');button.click();return true;
      })()`);
      const afterNavigation=await snapshot();
      if(afterNavigation.ok&&[afterNavigation.model,afterNavigation.effort,afterNavigation.serviceTier].join('|')!==[initial.model,initial.effort,initial.serviceTier].join('|')) {
        const source=fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_desktop_ui.js'),'utf8');
        const restored=await evaluate('(async()=>{const ui='+source+';return await ui.models('+JSON.stringify({model:initial.model,effort:initial.model==='default'?'':initial.effort,serviceTier:initial.model==='default'?'':initial.serviceTier})+');})()');
        assert.equal(restored.ok,true,'Original navigation picker settings restored');
      }
    }
  }
  console.log(JSON.stringify({...report,originalSettingsRestored:true}));
})().catch(error=>{console.error(error.stack||String(error));process.exitCode=1;});
