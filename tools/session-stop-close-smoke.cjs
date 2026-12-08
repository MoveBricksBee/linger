// Real desktop/mobile UIs against isolated fixtures. Never touches live sessions.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const os = require('node:os');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP || os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const executablePath = process.env.CHROME_PATH || (process.platform === 'darwin'
  ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
  : 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe');
const root = path.join(__dirname, '../frontend');
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const responses = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
responses.get_state.sessions = ['a', 'b'].map(id => ({ id: 'cursor-' + id, platform: 'cursor',
  title: 'Session ' + id, workspace: 'C:/projects/demo', messages: [{ id: id + '-1', role: 'assistant',
    body: 'Saved history ' + id, ts: Date.now() - 1000 }] }));
responses.get_state.activeSessionId = 'cursor-a';
responses.get_state.activeRevision = 1;
responses.get_state.bridgeConnected = true;
responses.get_state.waitSnapshot.sessionRuntimeStatuses = {
  'cursor-a': { status: 'waitingUser' }, 'cursor-b': { status: 'waitingUser' },
};
responses.get_state.waitSnapshot.sessionQueueCounts = { 'cursor-a': 1, 'cursor-b': 1 };
const stub = `
const testAntigravity=location.search==='?antigravity';
localStorage.clear(); localStorage.setItem('linger:client-engine',testAntigravity?'antigravity':'cursor');
window.__responses=${JSON.stringify(responses)}; window.__stops=[]; window.__batches=[];
if(testAntigravity){
 const state=window.__responses.get_state;
 state.sessions=state.sessions.map(row=>({...row,id:row.id.replace('cursor','antigravity'),platform:'antigravity'}));
 state.activeSessionId='antigravity-a';
 state.stoppableSessionIds=state.sessions.map(row=>row.id);
 state.waitSnapshot.sessionRuntimeStatuses={'antigravity-a':{status:'waitingUser'},'antigravity-b':{status:'replying'}};
 state.waitSnapshot.sessionQueueCounts={'antigravity-a':1,'antigravity-b':1};
}
const listeners=new Map(); let counter=1;
window.__emitState=()=>{for(const [id,row] of listeners) if(row.event==='linger:state')
  window['_cb'+row.handler]({event:row.event,id,payload:structuredClone(window.__responses.get_state)});};
window.__TAURI_INTERNALS__={
  invoke:async(cmd,payload)=>{
    if(cmd==='plugin:event|listen'){const id=counter++;listeners.set(id,payload);return id;}
    if(cmd==='plugin:event|unlisten'){listeners.delete(payload.eventId);return null;}
    const state=window.__responses.get_state;
    if(cmd==='stop_sessions'){
      window.__batches.push(payload);
      return {stopped:[],failed:[]};
    }
    if(cmd==='stop_session'){
      window.__stops.push(payload);
      const revision=state.activeRevision;
      return new Promise((resolve,reject)=>{window.__finishStop=ok=>{
        if(!ok){reject('fixture stop failed');return;}
        delete state.waitSnapshot.sessionRuntimeStatuses[payload.sessionId];
        delete state.waitSnapshot.sessionQueueCounts[payload.sessionId];
        if(state.activeRevision===revision && state.activeSessionId===payload.sessionId){
          state.activeSessionId=state.sessions.find(s=>state.waitSnapshot.sessionRuntimeStatuses[s.id])?.id||null;
          state.activeRevision++;
        }
        window.__emitState();resolve({ok:true});
      };});
    }
    if(cmd==='set_active_session'){
      if(state.activeSessionId!==payload.id){state.activeSessionId=payload.id;state.activeRevision++;}
      window.__emitState();return {activeRevision:state.activeRevision};
    }
    return structuredClone(window.__responses[cmd]??null);
  },
  transformCallback:cb=>{const id=counter++;window['_cb'+id]=cb;return id;},
  metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},
  plugins:{path:{sep:'\\\\',delimiter:';'}}
};`;
const server = http.createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if (pathname === '/fixture.js') { res.setHeader('content-type', 'text/javascript; charset=utf-8'); return res.end(stub); }
  const file = path.resolve(root, pathname === '/' ? 'index.html' : pathname.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript; charset=utf-8' : file.endsWith('.css') ? 'text/css; charset=utf-8' : file.endsWith('.html') ? 'text/html; charset=utf-8' : 'application/octet-stream');
  let content = fs.readFileSync(file);
  if (pathname === '/') content = content.toString().replace('<head>', '<head><script src="/fixture.js"></script>');
  res.end(content);
});

(async () => {
  let browser, mobileMock;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath,
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const errors = [];
    if (!process.argv.includes('--mobile-only')) {
    const page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    page.setDefaultTimeout(10000);
    await page.setViewport({ width: 1280, height: 820 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'networkidle2' });
    const stop = '.linger-ui-main__tool-btn--stop';
    const stopCurrent = async () => {
      const count = await page.evaluate(() => window.__stops.length);
      await page.click(stop); await page.click(stop);
      await page.waitForFunction(n => window.__stops.length === n + 1, {}, count);
    };
    await page.waitForSelector(stop);
    await stopCurrent();
    assert.equal(await page.$eval('.linger-ui-sidebar__item.active', el => el.dataset.sessionId), 'cursor-a', 'Pending stop keeps the view');
    await page.evaluate(() => window.__finishStop(true));
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId === 'cursor-b');
    // Navigation reveals the next waiting session's status filter. Stopped
    // history is offline, so inspect it through the explicit All filter.
    await page.$eval('.linger-ui-sidebar__status-chip[data-filter="all"]', el => el.click());
    await page.waitForSelector('[data-session-id="cursor-a"]');
    assert.ok(await page.$('[data-session-id="cursor-a"]'), 'Stopped history stays in the list');
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    await stopCurrent();
    await page.evaluate(() => window.__finishStop(true));
    await page.waitForFunction(() => !document.querySelector('.linger-ui-sidebar__item.active'));
    assert.equal(await page.$(stop), null, 'Last busy session closes into the empty view');
    await page.click('.linger-ui-sidebar__item[data-session-id="cursor-a"]');
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId === 'cursor-a');
    assert.ok((await page.$eval('.linger-ui-msgs', el => el.textContent)).includes('Saved history a'), 'Stopped history can be reopened');
    await page.evaluate(() => {
      window.__responses.get_state.waitSnapshot.sessionRuntimeStatuses['cursor-a'] = { status: 'waitingUser' };
      window.__responses.get_state.waitSnapshot.sessionQueueCounts['cursor-a'] = 1;
      window.__emitState();
    });
    // This fixture resumes the historical row externally; retain visibility
    // when its status changes from offline back to waiting.
    await page.$eval('.linger-ui-sidebar__status-chip[data-filter="all"]', el => el.click());
    await page.waitForFunction(() => document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId === 'cursor-a');
    await page.waitForSelector(stop);
    await stopCurrent();
    await page.evaluate(() => window.__finishStop(false));
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    assert.equal(await page.$eval('.linger-ui-sidebar__item.active', el => el.dataset.sessionId), 'cursor-a', 'Failure keeps the view');
    await stopCurrent();
    await page.click('.linger-ui-sidebar__item[data-session-id="cursor-b"]');
    await page.waitForFunction(() => window.__responses.get_state.activeSessionId === 'cursor-b');
    await page.evaluate(() => window.__finishStop(true));
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    assert.equal(await page.$eval('.linger-ui-sidebar__item.active', el => el.dataset.sessionId), 'cursor-b', 'A manual switch wins over the pending stop');

    await page.goto('http://127.0.0.1:' + server.address().port + '/?antigravity', { waitUntil:'networkidle2' });
    await page.waitForSelector(stop);
    const emitTargets = targets => page.evaluate(targets => {
      window.__responses.get_state.waitSnapshot.antigravityStopTargets = targets;
      window.__emitState();
    }, targets);
    const checkTargets = targets => page.waitForFunction(async expected => {
      const store = (await import('/assets/sessionStore-CmvC1bsE.js')).t();
      const live = store.wait_snapshot?.antigravityStopTargets ?? {};
      return JSON.stringify(live) === JSON.stringify(expected);
    }, {}, targets);
    const cursors = {'antigravity-a':'cursor-a', 'antigravity-b':'cursor-b'};
    const tokens = {'antigravity-a':'cursor-a.page-a', 'antigravity-b':'cursor-b.page-b'};
    await emitTargets(cursors);
    await checkTargets(cursors);
    await emitTargets(tokens);
    await checkTargets(tokens);
    await stopCurrent();
    assert.equal(await page.evaluate(() => window.__stops.at(-1).antigravityStopTarget), tokens['antigravity-a']);
    await page.evaluate(() => window.__finishStop(false));
    await page.waitForFunction(() => !document.querySelector('[data-deleting="1"]'));
    await page.click('.linger-ui-sidebar__status-chip[data-filter="all"]');
    await page.click('.linger-ui-sidebar__batch-manage');
    const batchBar = '.linger-ui-sidebar__batch-bar';
    await page.waitForSelector(batchBar, {visible:true});
    await page.click(batchBar + ' .linger-ui-sidebar__batch-btn');
    const batchStop = batchBar + ' .linger-ui-sidebar__batch-btn--danger:not([disabled])';
    await page.waitForSelector(batchStop, {visible:true});
    await page.click(batchStop);
    const confirmBatch = '.linger-ui-session-confirm-overlay .linger-ui-btn-pri';
    await page.waitForSelector(confirmBatch, {visible:true});
    await page.click(confirmBatch);
    await page.waitForFunction(() => window.__batches.length === 1);
    assert.deepEqual(await page.evaluate(() => window.__batches[0].antigravityStopTargets), tokens);
    await emitTargets({'antigravity-b':tokens['antigravity-b']});
    await checkTargets({'antigravity-b':tokens['antigravity-b']});
    console.log('Antigravity desktop applies added, replaced and removed stop targets; single and batch stop use the new tokens');
    }

    mobileMock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
      env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
    });
    const mobileUrl = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('Mobile fixture startup timed out')), 10000);
      mobileMock.once('error', error => { clearTimeout(timer); reject(error); });
      mobileMock.stdout.on('data', chunk => {
        const match = String(chunk).match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
      mobileMock.stderr.on('data', chunk => process.stderr.write(chunk));
    });
    const phone = await browser.newPage();
    phone.on('pageerror', error => { errors.push(error.message); console.error('mobile pageerror:', error.message); });
    phone.setDefaultTimeout(10000);
    await phone.setViewport({ width: 390, height: 844, isMobile: true });
    let stopRequest = null;
    await phone.setRequestInterception(true);
    phone.on('request', request => {
      if (new URL(request.url()).pathname === '/api/stop') stopRequest = request;
      else request.continue();
    });
    await phone.goto(mobileUrl + '/#k=mock', { waitUntil: 'networkidle2' });
    const tap = selector => phone.$eval(selector, el => el.click());
    const open = async id => {
      if (await phone.$eval('#list-screen', el => !el.hidden)) await tap('#status-filter [data-status="all"]');
      await phone.waitForSelector('.session-item[data-session-id="' + id + '"]');
      await tap('.session-item[data-session-id="' + id + '"]');
      await phone.waitForSelector('#chat-screen:not([hidden])');
    };
    const stopPhone = async selector => {
      stopRequest = null;
      await tap(selector); await tap(selector);
      const until = Date.now() + 5000;
      while (!stopRequest && Date.now() < until) await new Promise(resolve => setTimeout(resolve, 20));
      assert.ok(stopRequest, 'Mobile stop request sent');
    };
    const finishPhone = async (ok, details = {}) => {
      const request = stopRequest;
      const result = ok ? await fetch(mobileUrl + '/api/stop', { method: 'POST', body: request.postData() }).then(res => res.json())
        : { ok: false, error: 'fixture stop failed' };
      await request.respond({ status: 200, contentType: 'application/json', body: JSON.stringify({ ...result, ...details }) });
    };
    await open('s3');
    await phone.waitForSelector('#turn-dock #stop-btn:not([hidden])');
    await stopPhone('#stop-btn');
    await finishPhone(false, { error: 'Antigravity 停止结果待核对' });
    await phone.waitForFunction(() => document.querySelector('.turn-live-feedback:not([hidden])')?.textContent === '停止结果待核对');
    assert.equal(await phone.$eval('#chat-screen', el => el.hidden), false, 'An unconfirmed mobile stop keeps the chat open');
    await stopPhone('#stop-btn');
    await finishPhone(true, { stopOutcome: 'ended' });
    await phone.waitForSelector('#list-screen:not([hidden])');
    assert.ok(await phone.$('.session-item[data-session-id="s3"]'), 'Mobile history is retained');
    await open('s3');
    await phone.waitForSelector('#messages .msg');
    await tap('#back-btn');
    await phone.waitForSelector('#list-screen:not([hidden])');
    await open('s1');
    await phone.waitForSelector('#wait-bar:not([hidden])');
    await stopPhone('#wait-stop-btn');
    await tap('#back-btn');
    await phone.waitForSelector('#list-screen:not([hidden])');
    await open('s2');
    await finishPhone(true);
    await phone.waitForFunction(() => document.querySelector('.linger-feedback-sr')?.textContent.includes('停下'));
    assert.equal(await phone.$eval('#chat-screen', el => el.hidden), false, 'Mobile manual switch wins over the stop');
    assert.equal(await phone.$eval('#chat-title', el => el.textContent), 'mcp-4132-2');
    await tap('#back-btn');
    await phone.waitForSelector('#list-screen:not([hidden])');
    await open('s1');
    await phone.waitForSelector('#wait-bar:not([hidden])');
    await stopPhone('#wait-stop-btn');
    await finishPhone(true);
    await phone.waitForSelector('#list-screen:not([hidden])');
    assert.equal(await phone.$eval('#chat-screen', el => el.hidden), true, 'Waiting-user stop also closes the mobile chat');
    assert.deepEqual(errors, [], 'No UI runtime errors');
    console.log(process.argv.includes('--mobile-only')
      ? 'session-stop-close mobile smoke ok: replying/waiting/history/failure/manual switch'
      : 'session-stop-close smoke ok: desktop next/empty/history/failure/manual switch; mobile replying/waiting/history/failure/manual switch');
  } finally {
    if (browser) await browser.close();
    if (mobileMock && mobileMock.exitCode === null && mobileMock.signalCode === null && mobileMock.pid) {
      const exited = once(mobileMock, 'exit');
      mobileMock.kill();
      await exited;
    }
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
