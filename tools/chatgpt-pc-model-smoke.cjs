// Render the shipped desktop UI with a local IPC fixture; never sends prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const root = path.join(__dirname, '../frontend');
// Reuse the desktop startup responses already maintained by the settings smoke.
const settingsSource = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settingsSource.slice(settingsSource.indexOf('const settingsJson ='), settingsSource.indexOf('const stubJs =')) + '\nreturn responses;')();
const session = { id: 'mcp-pc-chatgpt', platform: 'chatgpt', title: 'PC model fixture',
  workspace: 'C:/project', messages: [], preferredModel: 'model-a', preferredEffort: 'low' };
responses.get_state.sessions = [session];
responses.get_state.activeSessionId = session.id;
responses.get_state.bridgeConnected = true;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = { [session.id]: { status: 'replying', label: '回复中' } };
const models = [
  { id: 'default', label: '默认', efforts: [], params: [] },
  ...['model-a', 'model-b', 'model-c', 'model-d', 'model-e', 'model-f', 'model-g'].map(id => ({ id,
    label: id === 'model-a' ? 'Model A' : id === 'model-b' ? 'Model B' : 'ChatGPT ' + id + ' extended',
    efforts: [{ id: 'low', label: '轻度', default: true }, { id: 'medium', label: '中等' },
      { id: 'high', label: '高' }, { id: 'xhigh', label: '超高' }, { id: 'max', label: '最高' }],
    params: [{ id: 'serviceTier', name: '速度 / 倍速', values: [
      { value: 'standard', label: '标准速度' }, { value: 'priority', label: id === 'model-a' ? 'Fast · 2x' : 'Fast · 1.5x' },
    ] }],
  })),
];
const stub = `
if (location.search.includes('model-error')) localStorage.clear();
localStorage.setItem('linger:client-engine', 'chatgpt');
window.__calls = []; window.__failModel = false; window.__failGet = false; window.__modelDelay = 0;
window.__getDelay = 0; window.__activeSaves = 0; window.__maxSaves = 0;
window.__model = {ok:true,engine:'chatgpt',model:'model-a',modelLabel:'Model A',effort:'low',effortLabel:'轻度',
  models:${JSON.stringify(models)},params:[{id:'serviceTier',value:'standard'}]};
const responses=window.__responses=${JSON.stringify(responses)}; let counter=1;
const listeners=new Map();
if (location.search.includes('offline-model-save')) {
 responses.get_state.waitSnapshot.sessionRuntimeStatuses = {};
 responses.get_state.bridgeConnected = false;
 window.__model={...window.__model,applied:false,pending:true,source:'saved',
   note:'设置已保存；会话当前离线，下次发送时应用并验证'};
}
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
 window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(responses.get_state)});};
if (location.search.includes('model-recovery')) {
 const known = location.search.includes('known');
 responses.get_state.sessions = [
  {id:'chatgpt-recovery-a',platform:'chatgpt',title:'Late binding',chatgptThreadId:known?'thread-a':'',messages:[]},
  {id:'chatgpt-recovery-b',platform:'chatgpt',title:'Other chat',chatgptThreadId:'thread-b',messages:[]},
 ];
 responses.get_state.activeSessionId='chatgpt-recovery-a';
 window.__model={...window.__model,model:known?'model-a':'',modelLabel:known?'Model A':'',
  effort:known?'high':'',effortLabel:known?'高':'',params:[],serviceTier:known?'priority':'',
  source:known?'recorded':'native',applied:false,pending:false};
 window.__failGet=location.search.includes('offline');
 window.__hangGet=location.search.includes('stall');
}
if (location.search.includes('fresh-group')) {
 responses.get_state.sessions = [{id:'chatgpt-group-new',platform:'chatgpt',title:'New group draft',workspace:'C:/project',messages:[]}];
 responses.get_state.activeSessionId = 'chatgpt-group-new';
 window.__getDelay = 2000;
}
if (location.search.includes('recorded-thread')) {
 responses.get_state.sessions = [{id:'chatgpt-recorded',platform:'chatgpt',title:'Existing MCP chat',messages:[]}];
 responses.get_state.activeSessionId = 'chatgpt-recorded';
 window.__model = {...window.__model,effort:'high',effortLabel:'高',source:'recorded',applied:false,pending:false,
   params:[],serviceTier:'',serviceTierLabel:''};
 if (location.search.includes('priority')) window.__model.serviceTier = 'priority';
 if (location.search.includes('standard')) window.__model.serviceTier = 'standard';
 if (location.search.includes('default')) window.__model = {...window.__model,model:'default',modelLabel:'默认',effort:'',effortLabel:'',serviceTier:'priority',serviceTierLabel:'Fast'};
}
if (location.search.includes('native-catalog')) {
 localStorage.removeItem('linger.chatgpt.modelCatalog.v1');
 responses.get_state.sessions = [{id:'chatgpt-native',platform:'chatgpt',title:'No desktop debug port',messages:[]}];
 responses.get_state.activeSessionId = 'chatgpt-native';
 window.__model = {...window.__model,model:'',modelLabel:'',effort:'',effortLabel:'',params:[],
   source:'native',applied:false,pending:false,note:'已读取当前账户可用模型；所选设置将在客户端连接后应用并确认'};
}
if (location.search.includes('model-error')) {
 responses.get_state.sessions = [{id:'chatgpt-model-error',platform:'chatgpt',title:'Connection failure',messages:[]}];
 responses.get_state.activeSessionId = 'chatgpt-model-error';
 window.__healthyModel = structuredClone(window.__model);
 window.__connectionError = 'ChatGPT 调试连接不可用（本机端口 9334）。请完全退出客户端，再用 --remote-debugging-port=9334 启动后重试';
 window.__getDelay = 300;
 if (location.search.includes('throw')) window.__failGet = true;
 else window.__model = {...window.__model,models:location.search.includes('cached') ? window.__model.models : [],
   source:location.search.includes('saved') ? 'saved' : 'recorded',applied:false,catalogError:window.__connectionError};
}
window.__getsCompleted = 0;
window.__TAURI_INTERNALS__={
 invoke:async (cmd,payload)=>{
  window.__calls.push([cmd,payload]);
  if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
  if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
  if(cmd==='set_active_session'){responses.get_state.activeSessionId=payload.id;window.__emitState();return null;}
  if(cmd==='linger_get_session_model') {
   if(window.__failGet) throw new Error(window.__connectionError || 'fixture picker not mounted');
   const snapshot=structuredClone(window.__model);
   if(window.__hangGet) await new Promise(resolve=>{window.__resolveGet=resolve;});
   if(window.__getDelay) await new Promise(r=>setTimeout(r,window.__getDelay));
   window.__getsCompleted++;
   return snapshot;
  }
  if(cmd==='linger_set_session_model'){
   window.__maxSaves=Math.max(window.__maxSaves,++window.__activeSaves);
   try {
   if(location.search.includes('offline-model-save') && !payload.deferApply) await new Promise(()=>{});
   if(window.__modelDelay) await new Promise(r=>setTimeout(r,window.__modelDelay));
   if(window.__failModel) throw new Error('fixture model rejected');
   const row=window.__model.models.find(row=>row.id===payload.model);
   window.__model={...window.__model,model:payload.model,modelLabel:row.label,
    effort:payload.effort,effortLabel:row.efforts.find(item=>item.id===payload.effort)?.label||'',params:payload.modelParams};
   if(window.__pendingNative) window.__model={...window.__model,transport:'silent',source:'saved',applied:false,pending:true,
     appliedEffort:'xhigh',pendingReason:'thread fixture already has an active writer',
     note:'设置已保存，等待静默引擎确认；下次发送前会重新应用'};
   return structuredClone(window.__model);
   } finally { window.__activeSaves--; }
  }
  if (window.__holdSubmit && /^submit_reply(?:_payload)?$/.test(cmd)) {
   await new Promise(resolve => { window.__resolveSubmit = resolve; });
   return true;
  }
  return structuredClone(responses[cmd]??null);
 }, transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id},
 metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
 plugins:{path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if (pathname === '/fixture.js') { res.setHeader('content-type', 'text/javascript'); return res.end(stub); }
  const file = path.join(root, pathname === '/' ? 'index.html' : pathname.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : 'application/octet-stream');
  let content = fs.readFileSync(file);
  if (pathname === '/') content = content.toString().replace('<head>', '<head><script src="/fixture.js"></script>');
  res.end(content);
});

(async () => {
  const executablePath = runtime.browserPath();
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser, page;
  const errors = [], send = '.linger-ui-composer__send-inline';
  try {
    browser = await puppeteer.launch({ executablePath, headless: true, args: ['--no-first-run', '--disable-gpu'] });
    page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 1280, height: 820 });
    page.setDefaultTimeout(10000);
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    await page.waitForSelector('.linger-ui-composer__model');
    assert.equal(await page.$('.linger-ui-composer__mode'), null, 'ChatGPT has no unconnected session modes');
    assert.equal(await page.$eval('.linger-ui-composer__model', button => button.disabled), false, 'Picker available while replying');
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('[data-session-model="model-b"]');
    const assertUnifiedPicker = async (allModels = true) => {
      const layout = await page.evaluate(all => {
        const menu = document.querySelector('.linger-ui-composer__model-pop');
        const rect = menu.getBoundingClientRect();
        const list = menu.querySelector('.linger-ui-composer__model-list');
        const buttons = menu.querySelectorAll(all ? 'button' : '[data-session-effort], [data-session-param]');
        const visible = Array.from(buttons).every(button => {
          const r = button.getBoundingClientRect();
          const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          return r.top >= rect.top && r.bottom <= rect.bottom && r.left >= rect.left && r.right <= rect.right &&
            (hit === button || button.contains(hit));
        });
        return { visible, inViewport: rect.top >= 0 && rect.left >= 0 && rect.right <= innerWidth && rect.bottom <= innerHeight,
          scrolled: menu.scrollTop, listScrolls: list.scrollHeight > list.clientHeight,
          models: menu.querySelectorAll('[data-session-model]').length,
          efforts: menu.querySelectorAll('[data-session-effort]').length,
          speeds: menu.querySelectorAll('[data-session-param="serviceTier"]').length };
      }, allModels);
      assert.equal(layout.visible, true, JSON.stringify(layout));
      assert.equal(layout.inViewport, true, JSON.stringify(layout));
      assert.equal(layout.scrolled, 0, 'All sections visible on first open without scrolling the panel');
      assert.equal(layout.efforts, 5); assert.equal(layout.speeds, 2);
      return layout;
    };
    assert.equal((await assertUnifiedPicker()).models, 8);
    if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2]) });
    await page.click('.linger-ui-composer__model');
    await page.setViewport({ width: 900, height: 640 });
    await page.click('.linger-ui-composer__model');
    await assertUnifiedPicker();
    await page.click('.linger-ui-composer__model');
    await page.evaluate(() => {
      window.__originalModels = structuredClone(window.__model.models);
      window.__model.models.push(...Array.from({ length: 24 }, (_, i) => ({ id: 'extra-' + i, label: 'Extra model ' + i, efforts: [], params: [] })));
    });
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('[data-session-model="extra-23"]');
    assert.equal((await assertUnifiedPicker(false)).listScrolls, true, 'Long list scrolls separately from effort and speed');
    await page.click('[data-session-model="extra-23"]');
    await page.waitForFunction(() => document.querySelector('[data-session-model="extra-23"]').getAttribute('aria-selected') === 'true');
    await page.click('[data-session-model="model-a"]');
    await page.waitForSelector('[data-session-effort="high"]');
    await page.click('.linger-ui-composer__model');
    await page.evaluate(() => { window.__model.models = window.__originalModels; });
    await page.setViewport({ width: 1280, height: 820 });
    await page.click('.linger-ui-composer__model');
    await page.waitForFunction(() => document.querySelectorAll('[data-session-model]').length === 8);
    await page.click('[data-session-effort="high"]');
    await page.waitForFunction(() => document.querySelector('[data-session-effort="high"]').getAttribute('aria-selected') === 'true');
    await page.click('[data-session-param="serviceTier"][data-param-value="priority"]');
    await page.waitForFunction(() => document.querySelector('[data-param-value="priority"]').getAttribute('aria-pressed') === 'true');
    let saved = await page.evaluate(() => window.__calls.filter(call => call[0] === 'linger_set_session_model').at(-1)[1]);
    assert.equal(saved.sessionId, session.id);
    assert.equal(saved.effort, 'high');
    assert.deepEqual(saved.modelParams, [{ id: 'serviceTier', value: 'priority' }]);
    assert.ok(await page.$eval('.linger-ui-composer__model', button => button.textContent.includes('高') && button.textContent.includes('2x')));
    assert.equal(await page.$eval('[data-param-value="priority"]', button => button.classList.contains('is-active')), true);
    const savedChip = await page.$eval('.linger-ui-composer__model', button => button.textContent);
    await page.click('.linger-ui-composer__model');
    await page.evaluate(() => { window.__failGet = true; });
    await page.click('.linger-ui-composer__model');
    await page.waitForFunction(() => document.querySelector('.toast, .base-toast') ||
      document.body.textContent.includes('fixture picker not mounted'));
    assert.equal(await page.$eval('.linger-ui-composer__model', button => button.textContent), savedChip, 'Saved settings survive a failed refresh');
    assert.equal(await page.$eval('[data-param-value="priority"]', button => button.getAttribute('aria-pressed')), 'true');
    await page.evaluate(() => { window.__failGet = false; });
    await page.click('[data-session-model="model-b"]');
    await page.waitForFunction(() => document.querySelector('[data-param-value="priority"]').textContent.includes('1.5x'));
    assert.equal(await page.$eval('[data-param-value="standard"]', button => button.getAttribute('aria-pressed')), 'true');
    await page.click('[data-session-model="default"]');
    await page.waitForFunction(() => !document.querySelector('[data-session-effort]') && !document.querySelector('[data-session-param]'));
    saved = await page.evaluate(() => window.__calls.filter(call => call[0] === 'linger_set_session_model').at(-1)[1]);
    assert.equal(saved.effort, ''); assert.deepEqual(saved.modelParams, []);
    await page.click('[data-session-model="model-a"]');
    await page.waitForSelector('[data-session-effort="high"]');
    await page.evaluate(() => { window.__failModel = true; window.__modelDelay = 250; });
    await page.click('[data-session-effort="high"]');
    assert.equal(await page.$eval('[data-param-value="priority"]', button => button.disabled), false, 'Choices remain responsive while saving');
    await page.waitForFunction(() => document.querySelector('.linger-ui-composer__model-pop').getAttribute('aria-busy') === 'false' &&
      document.querySelector('[data-session-effort="low"]').getAttribute('aria-selected') === 'true');
    assert.equal(await page.$eval('[data-param-value="standard"]', button => button.getAttribute('aria-pressed')), 'true');
    await page.evaluate(() => { window.__failModel = false; window.__modelDelay = 450; window.__getDelay = 1200; });
    await page.click('.linger-ui-composer__model');
    await page.click('.linger-ui-composer__model');
    assert.ok(await page.$('[data-session-model="model-b"]'), 'Warm menu opens before delayed GET completes');
    const posts = await page.evaluate(() => window.__calls.filter(c => c[0] === 'linger_set_session_model').length);
    await page.evaluate(() => {
      document.querySelector('[data-session-model="model-b"]').click();
    });
    await page.waitForFunction(() => document.querySelector('[data-session-model="model-b"]').getAttribute('aria-selected') === 'true');
    await page.evaluate(() => {
      document.querySelector('[data-session-effort="high"]').click();
      document.querySelector('[data-param-value="priority"]').click();
    });
    await page.type('.linger-ui-composer [contenteditable="true"]', 'keep draft while settings save');
    await page.keyboard.press('Enter');
    assert.equal(await page.evaluate(() => window.__calls.filter(c => /^submit_reply(?:_payload)?$/.test(c[0])).length), 0,
      'Enter cannot send before the final queued settings are saved');
    assert.deepEqual(await page.$eval(send, button => ({
      state: button.dataset.sendProgress, label: button.innerText, busy: button.getAttribute('aria-busy'), disabled: button.disabled,
    })), { state: 'preparing', label: '准备中…', busy: 'true', disabled: true });
    assert.ok(await page.$eval('.linger-ui-composer [contenteditable="true"]', node => node.textContent.includes('keep draft while settings save')));
    await page.waitForFunction(() => document.querySelector('.linger-ui-composer__model-pop').getAttribute('aria-busy') === 'false');
    await page.waitForSelector(send + ':enabled:not([data-send-progress])');
    const rapid = await page.evaluate(() => ({ current: window.__model, max: window.__maxSaves,
      posts: window.__calls.filter(c => c[0] === 'linger_set_session_model').length }));
    assert.equal(rapid.current.model, 'model-b'); assert.equal(rapid.current.effort, 'high');
    assert.equal(rapid.current.params[0].value, 'priority');
    assert.equal(rapid.max, 1, 'Requests remain serialized');
    assert.equal(rapid.posts - posts, 2, 'Rapid choices are combined into the final save');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.querySelector('.linger-ui-composer__queue-text')?.textContent.includes('keep draft while settings save'));
    await page.waitForFunction(() => window.__calls.filter(c => c[0] === 'linger_get_session_model').length > 0);
    await new Promise(resolve => setTimeout(resolve, 1250));
    assert.equal(await page.$eval('[data-session-model="model-b"]', n => n.getAttribute('aria-selected')), 'true', 'Late GET cannot replace final saved choice');
    // Silent native resume can fail because the official client owns the
    // writer. The saved intent and its pending status must survive refreshes.
    await page.evaluate(() => {window.__pendingNative=true;window.__modelDelay=0;window.__getDelay=0;});
    await page.$eval('[data-session-effort="xhigh"]',n=>n.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model-pop').getAttribute('aria-busy')==='false');
    await page.$eval('[data-session-effort="low"]',n=>n.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model-pop')?.textContent.includes('等待静默引擎确认'));
    await page.evaluate(()=>window.dispatchEvent(new Event('focus')));
    await new Promise(resolve=>setTimeout(resolve,2100));
    assert.equal(await page.$eval('[data-session-effort="low"]',n=>n.getAttribute('aria-selected')),'true','Native writer conflict must not restore xhigh');
    assert.equal(await page.$eval('.linger-ui-composer__model-pop',n=>n.textContent.includes('设置已同步')),false,'Pending settings cannot claim sync');
    await page.click('.linger-ui-composer__model');await page.click('.linger-ui-composer__model');
    await page.waitForFunction(()=>document.querySelector('[data-session-effort="low"]')?.getAttribute('aria-selected')==='true');
    console.log('PASS native writer conflict preserves low effort after delayed refresh and menu reopen');
    // A new group draft has neither a session snapshot nor saved preferences.
    // Reload also discards all in-memory snapshots; only capabilities survive.
    await page.goto('http://127.0.0.1:' + server.address().port + '/?fresh-group', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.linger-ui-composer__model');
    await page.$eval('.linger-ui-composer__model', button => button.click());
    await page.waitForSelector('[data-session-model="model-b"]', { timeout: 1000 });
    assert.equal(await page.evaluate(() => window.__getsCompleted), 0, 'New group options appear before the first GET finishes');
    assert.equal(await page.$$eval('[data-session-model][aria-selected="true"]', rows => rows.length), 0,
      'Capabilities must not select the previous session model');
    assert.equal(await page.$('[data-session-effort]'), null, 'Previous session effort is not inherited');
    assert.equal(await page.$('[data-session-param]'), null, 'Previous session speed is not inherited');
    await page.$eval('[data-session-model="model-b"]', button => button.click());
    await page.waitForFunction(() => window.__calls.some(([cmd]) => cmd === 'linger_set_session_model'));
    assert.equal(await page.evaluate(() => window.__calls.find(([cmd]) => cmd === 'linger_set_session_model')[1].sessionId), 'chatgpt-group-new');
    await page.waitForFunction(() => window.__getsCompleted > 0);
    assert.equal(await page.$eval('[data-session-model="model-b"]', n => n.getAttribute('aria-selected')), 'true',
      'First GET cannot overwrite a selection made from the cached directory');
    await page.goto('http://127.0.0.1:' + server.address().port + '/?fresh-group', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => window.__getsCompleted > 0);
    assert.ok(await page.$eval('.linger-ui-composer__model', button => button.textContent.includes('Model A')),
      'A fresh conversation shows the current model name after the client snapshot arrives');
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_set_session_model').length), 0,
      'Displaying the current model must not save an explicit preference');
    await page.goto('http://127.0.0.1:' + server.address().port + '/?recorded-thread', { waitUntil: 'networkidle2' });
    await page.waitForFunction(() => document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model A · 高'));
    const recordedChip = await page.$eval('.linger-ui-composer__model', button => button.textContent);
    assert.ok(!recordedChip.includes('沿用') && !recordedChip.includes('Fast'), 'Existing MCP chats show their own model and effort without another chat speed');
    assert.ok(recordedChip.includes('速度未确认'), 'Missing recorded speed is explicit instead of silently omitted');
    assert.equal(await page.evaluate(() => window.__calls.filter(([cmd]) => cmd === 'linger_set_session_model').length), 0,
      'Displaying recorded settings must not change a preference');
    await page.click('.linger-ui-composer__model');
    await page.waitForFunction(() => document.querySelector('.linger-ui-composer__model-pop')?.textContent.includes('最近一轮设置'));
    for (const [tier, label] of [['priority', 'Fast'], ['standard', '标准速度'], ['default', '默认']]) {
      await page.goto('http://127.0.0.1:' + server.address().port + '/?recorded-thread-' + tier, { waitUntil: 'networkidle2' });
      await page.waitForFunction(text => document.querySelector('.linger-ui-composer__model')?.textContent.includes(text), {}, label);
      if (tier === 'default') assert.equal(await page.$eval('.linger-ui-composer__model', button => button.textContent.trim()), '默认',
        'The default model cannot inherit a previous explicit speed');
      assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => cmd === 'linger_set_session_model')), false,
        'Restoring a recorded speed never saves model preferences');
    }
    for (const mode of ['throw', 'recorded', 'saved', 'cached']) {
      await page.goto('http://127.0.0.1:' + server.address().port + '/?model-error-' + mode, { waitUntil: 'networkidle2' });
      await page.click('.linger-ui-composer__model');
      await page.waitForFunction(() => document.querySelector('.linger-ui-composer__model-error')?.textContent.includes('9334'));
      assert.equal(await page.$eval('.linger-ui-composer__model-pop', node => node.getAttribute('aria-busy')), 'false');
      assert.equal(await page.$('.linger-ui-composer__model-row.is-loading'), null, mode + ': failure must stop the spinner');
      assert.equal(await page.$eval('.linger-ui-composer__model-pop', node => node.textContent.includes('正在读取模型')), false,
        mode + ': failure must also replace the loading text');
      assert.equal(await page.$eval('.linger-ui-composer__model-error', node => node.getAttribute('role')), 'alert');
      if (mode === 'recorded' && process.argv[3]) await page.screenshot({ path: path.resolve(process.argv[3]) });
      if (mode === 'cached') assert.equal(await page.$$eval('[data-session-model]', rows => rows.length), models.length,
        'Connection warnings preserve cached choices');
      const beforeRetry = await page.evaluate(() => {
        window.__failGet = false;
        window.__model = window.__healthyModel;
        window.__getDelay = 700;
        return window.__getsCompleted;
      });
      await page.click('[data-session-model-retry]');
      await page.waitForSelector('[data-session-model="model-b"]');
      await page.waitForFunction(() => !document.querySelector('.linger-ui-composer__model-error'));
      // Cached rows already exist; await the actual successful refresh too.
      await page.waitForFunction(count => window.__getsCompleted > count &&
        document.querySelector('.linger-ui-composer__model-pop')?.getAttribute('aria-busy') === 'false', {}, beforeRetry);
      assert.equal(await page.$('.linger-ui-composer__model-row.is-loading'), null);
      assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => cmd === 'linger_set_session_model')), false,
        'Retry reads the catalog without changing preferences');
    }
    await page.goto('http://127.0.0.1:' + server.address().port + '/?native-catalog', { waitUntil: 'networkidle2' });
    await page.waitForSelector('.linger-ui-composer__model');
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('[data-session-model="model-b"]');
    assert.equal(await page.$('.linger-ui-composer__model-error'), null, 'Native capabilities work without a CDP connection warning');
    assert.equal(await page.$$eval('[data-session-model][aria-selected="true"]', rows => rows.length), 0,
      'Native metadata cannot select a model on behalf of the desktop');
    assert.equal(await page.$('[data-session-effort]'), null);
    assert.equal(await page.evaluate(() => window.__calls.some(([cmd]) => cmd === 'linger_set_session_model')), false);
    // The same session first has capabilities only, then gets its exact thread
    // binding. No menu click or active-session change may be needed to recover.
    const recoveryUrl='http://127.0.0.1:'+server.address().port+'/?model-recovery';
    await page.goto(recoveryUrl, {waitUntil:'networkidle2'});
    await page.waitForFunction(()=>window.__getsCompleted>0);
    await page.evaluate(()=>{
      window.__model={...window.__model,model:'model-b',modelLabel:'Model B',effort:'high',effortLabel:'高',
        params:[{id:'serviceTier',value:'priority'}],source:'recorded'};
      window.__responses.get_state.sessions[0].chatgptThreadId='thread-a';
      window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model B · 高'),
      {timeout:1800});
    assert.equal(await page.evaluate(()=>window.__calls.some(([cmd])=>cmd==='linger_set_session_model')),false,
      'Late-binding display recovery must never save a model preference');
    if(process.argv[4])await page.screenshot({path:path.resolve(process.argv[4])});
    await page.evaluate(()=>{
      window.__model={...window.__model,model:'',modelLabel:'',effort:'',effortLabel:'',params:[],serviceTier:'',source:'native'};
      window.dispatchEvent(new Event('focus'));
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.title.includes('最近确认'));
    assert.ok(await page.$eval('.linger-ui-composer__model',b=>b.textContent.includes('Model B · 高')),
      'A capability-only refresh preserves this thread model and effort');
    // A failed/empty refresh keeps only this chat's model evidence and options.
    await page.evaluate(()=>{window.__failGet=true;});
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('.linger-ui-composer__model-error');
    assert.ok(await page.$eval('.linger-ui-composer__model',b=>b.textContent.includes('Model B')));
    assert.equal(await page.$$eval('[data-session-model]',rows=>rows.length),models.length);
    await page.evaluate(()=>{
      window.__failGet=false;
      window.__model={...window.__model,model:'model-c',modelLabel:'Model C'};
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model C'),
      {timeout:9000});
    assert.equal(await page.$('.linger-ui-composer__model-error'),null,'Connection recovery retries automatically');
    // Switching to an unknown chat cannot carry A's settings into B, even if
    // its request fails. Returning to A recovers its own remembered evidence.
    await page.evaluate(()=>{
      window.__failGet=true;
      const read=Storage.prototype.getItem;
      Storage.prototype.getItem=function(key){
        if(key.startsWith('linger.chatgpt.'))throw new Error('fixture storage unavailable');
        return read.call(this,key);
      };
    });
    await page.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-recovery-b"]',button=>button.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('读取失败'));
    assert.equal(await page.$eval('.linger-ui-composer__model',b=>/Model [ABC]/.test(b.textContent)),false);
    await page.$eval('.linger-ui-sidebar__item[data-session-id="chatgpt-recovery-a"]',button=>button.click());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model C'));
    // A page reload while disconnected preserves this exact thread's display,
    // without converting cached evidence into a saved/applied preference.
    await page.goto(recoveryUrl+'-known-offline', {waitUntil:'networkidle2'});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model C'));
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('.linger-ui-composer__model-error');
    assert.ok(await page.$eval('.linger-ui-composer__model-pop',n=>n.textContent.includes('最近确认')));
    assert.equal(await page.evaluate(()=>window.__calls.some(([cmd])=>cmd==='linger_set_session_model')),false);
    // A new preference frame for the same session supersedes the older cache.
    await page.evaluate(()=>{
      Object.assign(window.__responses.get_state.sessions[0],{preferredModel:'model-b',preferredModelLabel:'Model B',preferredEffort:'low'});
      window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model B'));
    await page.evaluate(()=>{
      window.__responses.get_state.sessions[0].preferredServiceTier='standard';window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('标准速度'));
    await page.goto(recoveryUrl+'-known-stall', {waitUntil:'networkidle2'});
    await page.waitForFunction(()=>typeof window.__resolveGet==='function');
    await page.evaluate(()=>{
      window.__hangGet=false;
      window.__model={...window.__model,model:'model-g',modelLabel:'Model G'};
      window.__responses.get_state.sessions[0].chatgptThreadId='thread-rebound';window.__emitState();
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model G'),
      {timeout:1800});
    await page.evaluate(()=>window.__resolveGet());
    await new Promise(resolve=>setTimeout(resolve,100));
    assert.ok(await page.$eval('.linger-ui-composer__model',b=>b.textContent.includes('Model G')),
      'The previous binding read cannot repaint the rebound thread');
    // A read that never settles must exit loading and be replaceable. Its late
    // result cannot overwrite the healthy retry, even when the session matches.
    await page.goto(recoveryUrl+'-stall', {waitUntil:'networkidle2'});
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('读取失败'),
      {timeout:18000});
    assert.equal(await page.$eval('.linger-ui-composer__model',b=>b.getAttribute('aria-busy')),'false');
    await page.evaluate(()=>{
      window.__hangGet=false;
      window.__model={...window.__model,model:'model-d',modelLabel:'Model D',source:'recorded'};
      window.dispatchEvent(new Event('focus'));
    });
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model')?.textContent.includes('Model D'));
    await page.evaluate(()=>window.__resolveGet());
    await new Promise(resolve=>setTimeout(resolve,100));
    assert.ok(await page.$eval('.linger-ui-composer__model',b=>b.textContent.includes('Model D')));
    assert.equal(await page.evaluate(()=>window.__calls.some(([cmd])=>cmd==='linger_set_session_model')),false);
    // An offline thread must save intent without awaiting thread recovery.
    await page.goto('http://127.0.0.1:' + server.address().port + '/?offline-model-save', {waitUntil:'networkidle2'});
    await page.click('.linger-ui-composer__model');
    await page.waitForSelector('[data-session-model="model-b"]');
    await page.click('[data-session-model="model-b"]');
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model-pop')?.getAttribute('aria-busy')==='false');
    assert.equal(await page.evaluate(()=>window.__calls.filter(c=>c[0]==='linger_set_session_model').at(-1)[1].deferApply),true);
    await page.evaluate(()=>window.__emitState());
    await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__model-pop')?.getAttribute('aria-busy')==='false');
    await page.click('.linger-ui-composer__model');
    await page.type('.linger-ui-composer [contenteditable="true"]','offline send after model save');
    await page.evaluate(() => { window.__holdSubmit = true; });
    await page.keyboard.press('Enter');
    try {
      await page.waitForFunction(() => typeof window.__resolveSubmit === 'function');
      await page.waitForSelector(send + '[data-send-progress="sending"][data-linger-send="pending"]');
      assert.deepEqual(await page.$eval(send, button => ({
        label: button.innerText, busy: button.getAttribute('aria-busy'), disabled: button.disabled,
        spinner: getComputedStyle(button.querySelector('.bx-spin')).visibility,
        overlay: getComputedStyle(button, '::after').content,
      })), { label: '发送中…', busy: 'true', disabled: true, spinner: 'visible', overlay: 'none' });
    } finally {
      await page.evaluate(() => window.__resolveSubmit?.());
    }
    await page.waitForSelector(send + '[aria-busy="false"]:not([data-send-progress])');
    console.log('PASS offline model save defers recovery, clears saving and allows send');
    assert.deepEqual(errors, []);
    console.log('PC ChatGPT model picker passed: layout, serialized saves, late binding, speed-only updates, automatic recovery, offline reload, blocked storage, timeout/late-response protection and session isolation; no page errors or recovery preference writes.');
  } catch (error) {
    if (page) console.error(JSON.stringify({ errors, calls: await page.evaluate(() => window.__calls?.slice(-12)),
      body: await page.$eval('body', el => el.innerText.slice(-1800)) }));
    throw error;
  } finally { try { await browser?.close(); } finally { server.close(); } }
})().catch(error => { console.error(error.stack || error.message); process.exitCode = 1; });
