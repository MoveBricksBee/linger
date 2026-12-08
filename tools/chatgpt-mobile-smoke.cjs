// Mobile viewport integration against the real app.js and a local HTTP fixture.
// Does not contact the signed-in desktop or submit any real model prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process'), originalSpawn = cp.spawn;
cp.spawn = (command, args, options) => originalSpawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(process.env.LINGER_PUPPETEER_MODULE || path.join(process.env.TEMP || require('node:os').tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const web = path.join(__dirname, '../src-tauri/src/mobile/web');
const composeCacheOnly = process.argv.includes('--compose-cache-only');
const composeCatalogScopes = { desktop: 'desktop-a', silent: 'silent-a' };
let silentComposeDefault = 'Model D extended';
let composeCatalogHold;
const sessions = [{ id: 'chatgpt-existing', platform: 'chatgpt', title: 'Existing chat',
  workspace: 'C:/project', messages: [], lastTs: Date.now(), messageCount: 0 }];
const requests = [], streams = new Map(), errors = [];
let failReply = false;
let receiptMode = '';
const sendReceipts = new Map();
let failModelRead = false;
let queueReply = false;
let modelReadDelay = 0, modelSaveDelay = 0;
let modelSaveBarrier;
let modelSaveMode = 'applied', modelSelectionDisabled = false;
let unconfirmedSnapshot = true;
const busyModelNote = '设置已保存；客户端正在处理回复，下一次发送时应用到对应线程';
const desktopDefaults = { model: 'Model A', effort: 'low', serviceTier: 'standard' };
const desktopSelections = new Map(), pendingSelections = new Map();
const outboxes = {};
let failMirrorOnce = true;
let quota = { primary: { usedPercent: 33, windowDurationMins: 300, resetsAt: 1792690893 },
  secondary: { usedPercent: 40, windowDurationMins: 10080, resetsAt: 1793154522 }, updatedAt: Date.now() };
const waiting = {};
const models = ['Model A', 'Model B', 'Model C extended', 'Model D extended', 'Model E', 'Model F', 'Model G'].map(id => ({ id, label: id,
  efforts: [{ id: 'low', label: '轻度', default: true }, { id: 'medium', label: '中等' },
    { id: 'high', label: '高' }, { id: 'xhigh', label: '超高' }, { id: 'max', label: '最高' }],
  params: [{ id: 'serviceTier', name: '速度 / 倍速', values: [
    { value: 'standard', label: '标准速度' }, { value: 'priority', label: 'Fast · 1.5x speed', speedMultiplier: 1.5 },
  ] }],
}));
models.unshift({ id: 'default', label: '默认', efforts: [], params: [] });
const catalog = sid => {
  const pending = pendingSelections.get(sid);
  const current = pending || desktopSelections.get(sid) || desktopDefaults;
  const row = models.find(row => row.id === current.model);
  return { ok: true, engine: 'chatgpt', models, ...current,
    modelLabel: row?.label || current.model,
    effortLabel: row?.efforts.find(item => item.id === current.effort)?.label || current.effort,
    params: current.serviceTier ? [{ id: 'serviceTier', value: current.serviceTier }] : [],
    source: pending || (sid === 'chatgpt-unconfirmed' && unconfirmedSnapshot) ? 'saved' : sid === 'chatgpt-recorded' ? 'recorded' : 'desktop', sourceRevision: 2,
    applied: !pending && sid !== 'chatgpt-recorded' && !(sid === 'chatgpt-unconfirmed' && unconfirmedSnapshot), pending: !!pending, modelSelectionDisabled,
    note: pending ? '设置已保存，尚未应用到客户端；将在下一次发送时应用到对应线程' : '已在 ChatGPT 客户端生效' };
};
const frame = view => ({ sessions, viewSessionId: view || null,
  activeSession: (()=>{const session=sessions.find(s=>s.id===view);if(!session)return null;const copy={...session};delete copy.platform;return copy;})(),
  waitSnapshot: { queueLength: 0, pendingWaits: [], sessionQueueCounts: {}, sessionRuntimeStatuses: waiting, sessionFronts: {} },
  composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] },
  bridgeConnected: true, chatgptPortUp: true, outbox: outboxes[view] || [],
  outboxCounts: Object.fromEntries(Object.entries(outboxes).map(([id, rows]) => [id, rows.length])),
  chatgptComposeCatalogScopes: composeCacheOnly ? composeCatalogScopes : undefined,
  accountQuota: { percent: 99, email: 'wrong-cursor-account', chatgpt: quota }, ts: Date.now() });
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  const route = url.pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  let raw = '';
  for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  const transport = url.searchParams.get('transport') || 'desktop';
  if (route.startsWith('/api/')) requests.push({ route, method: req.method, body, transport });
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    const client = url.searchParams.get('client');
    streams.set(client, { res, view: null });
    res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
    res.on('close', () => streams.delete(client));
    return;
  }
  if (route === '/api/state') return json(frame(url.searchParams.get('view')));
  if (route === '/api/connection') return json({ ok: true, workspaceId: 'mobile-smoke', userId: 'fixture',
    generation: 1, capabilities: ['workspace-guard-v1'] });
  if (route === '/api/view') {
    const entry = streams.get(url.searchParams.get('client'));
    if (entry) entry.view = body.sessionId;
    return json({ ok: true, frame: frame(body.sessionId) });
  }
  if (route === '/api/chatgpt/models') {
    const snapshot = catalog();
    if (composeCacheOnly) {
      snapshot.catalogScope = composeCatalogScopes[transport];
      if (transport === 'silent') snapshot.model = silentComposeDefault;
      if (composeCatalogHold?.transport === transport) {
        const hold = composeCatalogHold;
        composeCatalogHold = null;
        hold.started();
        await hold.resume;
      }
    }
    return json(snapshot);
  }
  if (route === '/api/mirror/archive') {
    if (body.kind === 'body') return json({text:'cargo test\n\nfull terminal output',nextOffset:31,totalChars:31,done:true,revision:'1'});
    return json({composerId:body.composerId,cursor:1,sourceGeneration:'mobile-smoke',reset:true,totalSteps:1,hasMore:false,before:'visible-command',steps:[{
      bubbleId:'visible-command',kind:'tool',label:'run_terminal_command_v2',detail:'cargo test',status:'completed',
      sequence:1,revision:'1',createdAt:new Date().toISOString(),expandable:true,
    }]});
  }
  if (route === '/api/mirror/subscribe' || route === '/api/mirror/get') {
    if (route === '/api/mirror/subscribe' && failMirrorOnce) {
      failMirrorOnce = false;
      res.statusCode = 404;
      return json({ ok: false, error: 'client not connected' });
    }
    const id = body.composerId || url.searchParams.get('composerId');
    return json({ composerId: id, order: ['visible-command'], totalSteps: 1, steps: [{
      bubbleId: 'visible-command', kind: 'tool', label: 'run_terminal_command_v2', detail: 'cargo test',
      status: 'completed', durationMs: 1000, _ts: Date.now(), createdAt: new Date().toISOString(), expandable: true,
    }] });
  }
  if (route === '/api/chatgpt/create') {
    const id = 'chatgpt-created-' + sessions.length;
    sessions.push({ id, platform: 'chatgpt', title: id, workspace: body.cwd,
      preferredModel: body.model, preferredEffort: body.effort, params: body.modelParams,
      preferredServiceTier: body.modelParams?.find(row => row.id === 'serviceTier')?.value || '',
      messages: [], messageCount: 0, lastTs: Date.now() });
    desktopSelections.set(id, { model: body.model || desktopDefaults.model,
      effort: body.effort || 'low', serviceTier: body.modelParams?.find(row => row.id === 'serviceTier')?.value || 'standard' });
    return json({ ok: true, sessionId: id });
  }
  if (route === '/api/session-model') {
    if (req.method === 'GET' && failModelRead) return json({ ok: false, error: 'fixture model reconnecting' });
    const sid = body.sessionId || url.searchParams.get('sessionId');
    const snapshot = structuredClone(catalog(sid));
    if (req.method === 'GET' && modelReadDelay) await new Promise(resolve => setTimeout(resolve, modelReadDelay));
    if (req.method === 'POST' && modelSaveDelay) await new Promise(resolve => setTimeout(resolve, modelSaveDelay));
    if (req.method === 'POST' && modelSaveBarrier) await modelSaveBarrier;
    if (req.method === 'POST') {
      if (modelSaveMode === 'failed') return json({ ok: false, error: 'fixture desktop rejected settings' });
      const next = { model: body.model, effort: body.effort || 'low',
        serviceTier: body.modelParams?.find(row => row.id === 'serviceTier')?.value || 'standard' };
      Object.assign(sessions.find(s => s.id === sid), {
        preferredModel: next.model, preferredEffort: next.effort,
        params: body.modelParams, preferredServiceTier: next.serviceTier,
      });
      if (modelSaveMode === 'pending' || modelSaveMode === 'thread-busy') pendingSelections.set(sid, next);
      else { pendingSelections.delete(sid); desktopSelections.set(sid, next); }
      if (modelSaveMode === 'thread-busy') return json({ ...catalog(sid), pendingReason: 'thread-busy', note: busyModelNote });
    }
    return json(req.method === 'POST' ? catalog(sid) : snapshot);
  }
  if (route === '/api/reply-status') {
    const receipt = sendReceipts.get(url.searchParams.get('requestId'));
    assert.ok(receipt, 'Poll the original submission key');
    assert.equal(url.searchParams.get('sessionId'), receipt.body.sessionId);
    receipt.polls++;
    if (receipt.mode === 'unknown') {
      res.statusCode = 404;
      return json({ ok: false, deliveryUnknown: true, error: 'send receipt not found' });
    }
    if (receipt.polls === 1) {
      res.statusCode = 504;
      return json({ ok: false, error: 'desktop did not answer' });
    }
    if (receipt.polls === 2) { res.statusCode = 202; return json({ ok: true, pending: true }); }
    if (receipt.mode === 'rejected') {
      res.statusCode = 500;
      return json({ ok: false, deliveryRejected: true, error: 'fixture receipt rejected' });
    }
    if (!receipt.delivered) {
      receipt.delivered = true;
      const session = sessions.find(s => s.id === receipt.body.sessionId);
      session.title = receipt.body.text;
      session.messages.push({ id: 'receipt-message-' + session.messages.length, role: 'user', body: receipt.body.text, ts: Date.now() });
      session.messageCount = session.messages.length;
    }
    return json({ ok: true });
  }
  if (route === '/api/reply') {
    if (receiptMode) {
      assert.ok(body.requestId);
      assert.equal(sendReceipts.has(body.requestId), false, 'Never repeat a submission');
      sendReceipts.set(body.requestId, { body, mode: receiptMode, polls: 0 });
      // The job was reserved but its initial acknowledgement was lost.
      res.statusCode = 504;
      return json({ ok: false, error: 'desktop did not answer' });
    }
    if (failReply === 'http') {
      res.statusCode = 500;
      return json({ ok: false, deliveryRejected: true, error: 'ChatGPT 页面响应较慢，本次提问未发送；输入内容已保留，可以重试' });
    }
    if (failReply) return json({ ok: false, deliveryRejected: true, error: 'fixture send failed' });
    if (queueReply) {
      const rows = outboxes[body.sessionId] ||= [];
      const id = 'queued-' + rows.length;
      rows.push({ id, text: body.text, ts: Date.now(), imageCount: body.images?.length || 0,
        images: structuredClone(body.images || []) });
      return json({ ok: true, queued: true, id, ...(queueReply === 'missing-position' ? {} : { position: rows.length }) });
    }
    const session = sessions.find(s => s.id === body.sessionId);
    session.title = body.text;
    session.messages.push({ id: 'message-' + session.messages.length, role: 'user', body: body.text, ts: Date.now() });
    session.messageCount = session.messages.length;
    return json({ ok: true });
  }
  if (route.startsWith('/api/')) return json({ ok: true, commands: [], clients: [], steps: [] });
  if (route === '/mirror-history.js') { res.setHeader('content-type','text/javascript'); return res.end(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-mirror-history.js'))); }
  if (route === '/artifacts.js' || route === '/artifacts.css') {
    res.setHeader('content-type',route.endsWith('.css')?'text/css':'text/javascript');return res.end(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-artifacts'+path.extname(route))));
  }
  if (route.startsWith('/format-assets/')) {
    const name=path.basename(route),file=path.join(__dirname,'../frontend/assets',name);
    if(!/^(?:linger-format(?:-highlighter)?\.(?:js|css)|linger-interactions\.(?:js|css)|linger-chatgpt-reset\.(?:js|css)|linger-chatgpt-mirror\.js|highlight-[\w.-]+\.js|rolldown-runtime-[\w-]+\.js)$/.test(name)||!fs.existsSync(file)){res.statusCode=404;return res.end();}
    res.setHeader('content-type',name.endsWith('.css')?'text/css':'text/javascript');return res.end(fs.readFileSync(file));
  }
  const file = path.join(web, route === '/' ? 'index.html' : route.slice(1));
  if (!file.startsWith(web + path.sep) || !fs.existsSync(file)) { res.writeHead(404); return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
  res.end(fs.readFileSync(file));
});

(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: process.env.LINGER_BROWSER_EXECUTABLE ||
    (process.platform === 'darwin' ? '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge' : 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'),
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  let page;
  try {
    page = await browser.newPage();
    page.setDefaultTimeout(7000);
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    page.on('pageerror', e => errors.push(e.message));
    await page.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin, 'fixture', 'mobile-smoke']);
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
      window.addEventListener('linger-autonomy-frame', event => {
        window.__composeCatalogScopes = event.detail?.chatgptComposeCatalogScopes;
      });
    });
    const tap = selector => page.$eval(selector, el => el.click());
    const push = () => { for (const entry of streams.values()) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n'); };
    const waitVisible = selector => page.waitForSelector(selector + ':not([hidden])', { timeout: 5000 });
    const showCompose = async () => {
      await page.waitForFunction(() => !document.getElementById('compose-btn').disabled);
      await tap('#compose-btn');
      await waitVisible('#create-mode-sheet');
      await tap('#create-conversation');
      await waitVisible('#compose-sheet');
    };
    const openCompose = async () => {
      await showCompose();
      await page.waitForFunction(() => !document.getElementById('compose-grok-model-peek').disabled &&
        !document.getElementById('compose-send').disabled);
      assert.equal(await page.$eval('#compose-grok-tools', el => el.hidden), false);
    };
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-session-id="chatgpt-existing"]');
    if (composeCacheOnly) {
      const peek = '#compose-grok-model-peek';
      const countReads = transport => requests.filter(row => row.route === '/api/chatgpt/models' && row.transport === transport).length;
      const closeCompose = async () => {
        await tap('#compose-close');
        await page.waitForSelector('#compose-sheet', { hidden: true });
      };
      const assertReady = async model => {
        assert.match(await page.$eval(peek, el => el.textContent), model);
        assert.equal(await page.$eval(peek, el => el.getAttribute('aria-busy')), 'false');
        assert.equal(await page.$eval('#compose-send', el => el.disabled), false);
      };
      const assertLoading = async () => {
        assert.equal(await page.$eval(peek, el => el.textContent), '正在读取…');
        assert.equal(await page.$eval('#compose-send', el => el.disabled), true);
      };
      const holdCatalog = (transport, stage) => {
        let start, release;
        const started = new Promise(resolve => { start = resolve; });
        const resume = new Promise(resolve => { release = resolve; });
        composeCatalogHold = { transport, started: start, resume };
        return { release, async wait() {
          let timeout;
          try {
            await Promise.race([started, new Promise((_, reject) => {
              timeout = setTimeout(() => reject(new Error('Missing catalog request for ' + stage)), 7000);
            })]);
          } finally { clearTimeout(timeout); }
        } };
      };
      const waitModel = model => page.waitForFunction((peek, model) =>
        document.querySelector(peek).textContent.startsWith(model), {}, peek, model);
      const ageSilentCache = () => page.evaluate(() => {
        const key = Object.keys(localStorage).find(key => key.endsWith('.chatgptComposeCatalog.v1:silent'));
        const saved = JSON.parse(localStorage.getItem(key));
        saved.at -= 31_000;
        localStorage.setItem(key, JSON.stringify(saved));
      });

      await openCompose();
      const cold = holdCatalog('silent', 'first open');
      await tap('[data-chatgpt-transport="silent"]');
      await cold.wait();
      await assertLoading();
      cold.release();
      await waitModel('Model D extended');
      await closeCompose();
      await showCompose();
      await assertReady(/Model D extended/);
      assert.equal(countReads('silent'), 1, 'A fresh silent catalog is reused without another read');

      await ageSilentCache();
      await closeCompose();
      silentComposeDefault = 'Model E';
      const refresh = holdCatalog('silent', 'background refresh');
      await showCompose();
      await refresh.wait();
      await assertReady(/Model D extended/);
      await closeCompose();
      await showCompose();
      await assertReady(/Model D extended/);
      assert.equal(countReads('silent'), 2, 'Reopening shares the in-flight refresh');
      await tap(peek);
      await tap('#compose-model-list [data-model="Model B"]');
      await tap('#compose-grok-effort [data-effort="high"]');
      await tap('#compose-chatgpt-speed [data-service-tier="priority"]');
      await tap('#compose-model-close');
      const refreshed = page.waitForResponse(res => new URL(res.url()).pathname === '/api/chatgpt/models');
      refresh.release();
      await (await refreshed).json();
      await page.waitForFunction(() => Object.keys(localStorage).some(key => key.endsWith('.chatgptComposeCatalog.v1:silent')
        && JSON.parse(localStorage.getItem(key)).payload.model === 'Model E'));
      await assertReady(/Model B.*高.*1\.5x/);

      await ageSilentCache();
      await closeCompose();
      const oldAccount = holdCatalog('silent', 'old account');
      await showCompose();
      await oldAccount.wait();
      await assertReady(/Model E/);
      const newAccount = holdCatalog('silent', 'new account');
      composeCatalogScopes.silent = 'silent-b';
      silentComposeDefault = 'Model F';
      push();
      await page.waitForFunction(() => window.__composeCatalogScopes?.silent === 'silent-b');
      await assertLoading();
      await newAccount.wait();
      newAccount.release();
      await waitModel('Model F');
      const oldResponse = page.waitForResponse(res => new URL(res.url()).pathname === '/api/chatgpt/models');
      oldAccount.release();
      await (await oldResponse).json();
      await assertReady(/Model F/);

      const desktopRefresh = holdCatalog('desktop', 'desktop refresh');
      await tap('[data-chatgpt-transport="desktop"]');
      await desktopRefresh.wait();
      await assertReady(/Model A/);
      const creating = page.waitForResponse(res => new URL(res.url()).pathname === '/api/chatgpt/create');
      await tap('#compose-send');
      await creating;
      desktopRefresh.release();
      assert.equal(requests.find(row => row.route === '/api/chatgpt/create').body.model, 'Model A');
      assert.deepEqual(errors, []);
      console.log('PASS: mobile ChatGPT compose reuses successful catalogs by channel and account, preserves edits during refresh, and creates with a refresh in flight.');
      return;
    }
    if (process.argv.includes('--model-feedback-only')) {
      const stop = '.swipe-wrap[data-session-id="chatgpt-existing"] .swipe-stop';
      assert.equal(await page.$eval(stop, el => el.disabled), true, 'Idle sessions cannot be interrupted');
      await tap('.session-item[data-session-id="chatgpt-existing"]');
      await waitVisible('#chat-screen');
      await tap('#status-filter [data-status="all"]');
      await page.type('#input', 'draft during a model save');
      await tap('#model-peek');
      await page.waitForSelector('#session-model-body [data-effort="high"]', { visible: true });
      assert.equal(await page.evaluate(() => typeof window.lingerInteractions?.notify), 'function');

      modelSaveMode = 'thread-busy';
      let finishSave;
      modelSaveBarrier = new Promise(resolve => { finishSave = resolve; });
      try {
        await tap('#session-model-body [data-model="Model B"]');
        await tap('#session-model-body [data-effort="high"]');
        await page.waitForSelector('#model-peek[aria-busy="true"]');
        waiting['chatgpt-existing'] = { status: 'replying', since: Date.now() };
        push();
        await page.waitForFunction(() => document.getElementById('input').placeholder.includes('排队'));
        assert.equal(await page.$eval(stop, el => el.disabled), false);
        assert.deepEqual(await page.$eval('#send-btn', el => ({
          state: el.dataset.sendProgress, label: el.innerText, disabled: el.disabled, busy: el.getAttribute('aria-busy'),
          spinner: el.querySelector('.spinner')?.getClientRects().length,
        })), { state: 'preparing', label: '准备中…', disabled: true, busy: 'true', spinner: 1 },
        'A state refresh must keep the model preparation feedback visible');
        await page.$eval('#send-btn', el => el.dispatchEvent(new Event('click', { bubbles: true })));
        assert.equal(requests.some(row => row.route === '/api/reply'), false);
        assert.equal(await page.$eval('#input', el => el.value), 'draft during a model save');
        assert.equal(await page.$('.linger-notice'), null);
      } finally {
        modelSaveBarrier = null;
        finishSave();
      }
      await page.waitForFunction(note => document.getElementById('session-model-note').textContent === note, {}, busyModelNote);
      await page.waitForSelector('#send-btn:enabled:not([data-send-progress])');
      assert.match(await page.$eval('#model-peek', el => el.textContent), /高.*待同步/);
      assert.equal(await page.$('.linger-notice'), null, 'A saved choice waiting for the desktop needs no warning card');

      modelSaveMode = 'failed';
      await tap('#session-model-body [data-value="priority"]');
      await page.waitForFunction(() => document.querySelector('.linger-notice-message')?.textContent.includes('fixture desktop rejected settings'));
      await page.waitForSelector('#send-btn:enabled:not([data-send-progress])');
      assert.equal(await page.$eval('#session-model-body [data-value="standard"]', el => el.classList.contains('on')), true);
      await tap('.linger-notice-close');
      await tap('#session-model-close');

      desktopSelections.set('chatgpt-existing', pendingSelections.get('chatgpt-existing'));
      pendingSelections.delete('chatgpt-existing');
      await page.waitForFunction(() => !document.getElementById('model-peek').textContent.includes('待同步'));
      assert.match(await page.$eval('#model-peek', el => el.textContent), /高/);
      await Promise.all([
        page.waitForResponse(res => new URL(res.url()).pathname === '/api/reply' && res.request().method() === 'POST'),
        tap('#send-btn'),
      ]);
      await page.waitForFunction(() => !document.getElementById('input').value);
      assert.deepEqual(requests.filter(row => row.route === '/api/reply').map(row => row.body.text), ['draft during a model save']);
      assert.deepEqual(errors, []);
      console.log('PASS: state refresh keeps sends blocked quietly during save; explicit send delivers the preserved draft once; pending is inline and save failures stay visible.');
      return;
    }
    if (process.argv.includes('--queue-only')) {
      waiting['chatgpt-existing'] = { status: 'replying', since: Date.now() - 31 * 60000 };
      await tap('.session-item[data-session-id="chatgpt-existing"]');
      push();
      await waitVisible('#chat-screen');
      await page.waitForFunction(() => document.getElementById('input').placeholder.includes('正在回复'));
      for (const mode of ['missing-position', true]) {
        queueReply = mode;
        await page.type('#input', 'queued followup ' + mode);
        await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
        await tap('#send-btn');
        await page.waitForFunction(needle => document.getElementById('toast').textContent.includes(needle), {},
          mode === true ? '第 2 位' : '已排队');
        const toast = await page.$eval('#toast', node => node.textContent);
        assert.ok(!toast.includes('undefined'), toast);
        if (mode === true) assert.ok(toast.includes('第 2 位'), toast);
        else assert.ok(!toast.includes('第 '), toast);
        await page.waitForFunction(text => document.getElementById('outbox').textContent.includes(text), {}, 'queued followup ' + mode);
      }
      assert.equal(outboxes['chatgpt-existing'].length, 2);
      assert.equal(requests.filter(row => row.route === '/api/reply').length, 2);
      assert.deepEqual(errors, []);
      console.log('PASS: long-running reply stays busy, queued sends preserve both messages, missing position is safe, valid position displays correctly; no page errors.');
      return;
    }
    assert.equal(await page.$eval('#quota-bar .quota-summary-value',el=>el.textContent),'60%');
    assert.equal(await page.$('#quota-bar .quota-pop'),null,'Remaining percentage is visible without opening details');
    await tap('#quota-bar .quota-icon');
    const quotaText = await page.$eval('#quota-bar', el => el.textContent);
    assert.ok(quotaText.includes('5 小时剩余67%') && quotaText.includes('每周剩余60%'));
    assert.match(await page.$eval('#quota-bar .quota-icon',el=>el.getAttribute('aria-label')),/剩余 60%/);
    const quotaArc = await page.$eval('#quota-bar .quota-ring-arc',el=>Number(el.getAttribute('stroke-dashoffset')));
    assert.ok(Math.abs(quotaArc-2*Math.PI*8*0.4)<0.01,'Mobile arc shows the lowest remaining allowance');
    assert.ok(!quotaText.includes('wrong-cursor-account') && !quotaText.includes('99%'));
    assert.equal(await page.$eval('#quota-bar', el => el.classList.contains('high')), false);
    if (process.argv.includes('--quota-only')) {
      const initialQuota = quota;
      quota = {authMode:'apiKey',quotaNote:'API Key 按量计费，客户端不提供余额或订阅额度；请在服务商控制台查看用量。',updatedAt:Date.now(),primary:{usedPercent:99}};
      push();
      await page.waitForFunction(()=>document.querySelector('#quota-bar .quota-icon')?.getAttribute('aria-label')==='ChatGPT API Key · 按量计费');
      assert.equal(await page.$eval('#quota-bar',el=>el.className),'quota-bar');
      assert.match(await page.$eval('#quota-bar .quota-pop',el=>el.textContent),/按量计费.*客户端[未不]提供/);
      assert.equal(await page.$('#quota-bar [role="meter"], #quota-bar .linger-reset-section'), null);
      assert.ok(!(await page.$eval('#quota-bar',el=>el.textContent)).includes('99%'));
      const apiOutput=path.join(__dirname,'../.linger-recon/api-key-auth-20261104/mobile-api-key.png');
      fs.mkdirSync(path.dirname(apiOutput),{recursive:true});await page.screenshot({path:apiOutput});
      for (const [value,remaining,tone] of [[0,'100%',''],[80,'20%','high'],[100,'0%','full'],[null,'—','error']]) {
        quota = {primary:{usedPercent:value,windowDurationMins:300},updatedAt:Date.now()};
        push();
        await page.waitForFunction(remaining=>document.querySelector('#quota-bar .quota-icon')?.getAttribute('aria-label').endsWith('剩余 '+remaining),{},remaining);
        assert.equal(await page.$eval('#quota-bar',el=>el.className),'quota-bar'+(tone?' '+tone:''));
        assert.ok((await page.$eval('#quota-bar .quota-pop',el=>el.textContent)).includes('5 小时剩余'+remaining));
        assert.equal(await page.$eval('#quota-bar .linger-usage-meter',el=>el.getAttribute('aria-valuenow')),
          value == null ? null : String(100 - value));
        assert.equal(await page.$eval('#quota-bar .quota-summary-value',el=>el.textContent),remaining);
        if(value==null) assert.ok(await page.$('#quota-bar .quota-ring-dash'));
        else {
          const offset=await page.$eval('#quota-bar .quota-ring-arc',el=>Number(el.getAttribute('stroke-dashoffset')));
          assert.ok(Math.abs(offset-2*Math.PI*8*value/100)<0.01,'Remaining arc at '+remaining);
        }
      }
      quota={primary:{usedPercent:88},error:'fixture quota timeout',updatedAt:Date.now()};push();
      await page.waitForFunction(()=>document.getElementById('quota-bar').textContent.includes('上次成功读取的数据'));
      assert.match(await page.$eval('#quota-bar .quota-icon',el=>el.getAttribute('aria-label')),/剩余 12%/);
      quota=initialQuota;push();
      await page.waitForFunction(()=>document.querySelector('#quota-bar .quota-icon').getAttribute('aria-label').endsWith('剩余 60%'));
      for(const [width,height] of [[320,568],[390,844],[430,932],[844,390]]) for(const theme of ['light','dark']) {
        await page.setViewport({width,height,isMobile:true});
        await page.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);
        push();
        await page.waitForFunction(()=>{
          const r=document.querySelector('#quota-bar .quota-pop').getBoundingClientRect();
          return document.documentElement.scrollWidth<=innerWidth&&r.left>=0&&r.right<=innerWidth&&r.top>=0&&r.bottom<=innerHeight;
        });
        const header=await page.evaluate(()=>{
          const box=selector=>document.querySelector(selector).getBoundingClientRect().toJSON();
          const quota=document.querySelector('#quota-bar .quota-icon'),r=quota.getBoundingClientRect();
          const hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
          return {client:box('#engine-more'),quota:box('#quota-bar .quota-icon'),create:box('#compose-btn'),reachable:quota===hit||quota.contains(hit)};
        });
        assert.ok(header.client.right<=header.quota.left&&header.quota.right<=header.create.left&&header.quota.right<=width&&header.reachable,JSON.stringify({width,theme,header}));
      }
      await page.setViewport({width:390,height:844,isMobile:true});
      if(await page.$eval('#quota-bar .quota-icon',el=>el.getAttribute('aria-expanded')==='true'))await tap('#quota-bar .quota-icon');
      const output=path.join(__dirname,'../.linger-recon/mobile-quota-remaining.png');
      fs.mkdirSync(path.dirname(output),{recursive:true});await page.screenshot({path:output});
      assert.deepEqual(errors,[]);
      assert.equal(requests.some(row=>row.route==='/api/reply'||row.route==='/api/chatgpt/create'),false);
      console.log('PASS: mobile remaining quota, minimum across periods, 0/100/missing/stale data, warning colors, 8 viewport/theme layouts; no model prompts.');
      return;
    }
    await tap('#quota-bar .quota-icon');
    // Empty creation and a selected model.
    await openCompose();
    console.log('mobile compose opened');
    await tap('#compose-grok-model-peek');
    await waitVisible('#compose-model-sheet');
    await tap('#compose-model-list [data-model="Model B"]');
    assert.deepEqual(await page.$$eval('#compose-grok-effort [data-effort]',buttons=>buttons.map(button=>[button.dataset.effort,button.textContent])),
      models.find(row=>row.id==='Model B').efforts.map(row=>[row.id,row.label]),'Creation uses native effort names and order verbatim');
    assert.deepEqual(await page.$$eval('#compose-chatgpt-speed [data-service-tier]',buttons=>buttons.map(button=>[button.dataset.serviceTier,button.textContent])),
      models.find(row=>row.id==='Model B').params[0].values.map(row=>[row.value,row.label]),'Creation uses native speed names and order verbatim');
    assert.equal(await page.$eval('#compose-chatgpt-speed-block .field-label',node=>node.textContent),models.find(row=>row.id==='Model B').params[0].name);
    await tap('#compose-grok-effort [data-effort="high"]');
    await tap('#compose-chatgpt-speed [data-service-tier="priority"]');
    assert.equal(await page.$eval('#compose-grok-model-peek', el => el.textContent.includes('高') && el.textContent.includes('1.5x')), true);
    await tap('#compose-model-list [data-model="default"]');
    assert.equal(await page.$eval('#compose-grok-effort-block', el => el.hidden), true);
    assert.equal(await page.$eval('#compose-chatgpt-speed-block', el => el.hidden), true);
    assert.equal(await page.$eval('#compose-grok-model-peek', el => el.textContent), '默认');
    await tap('#compose-model-list [data-model="Model B"]');
    assert.equal(await page.$eval('#compose-grok-effort [data-effort="low"]', el => el.classList.contains('on')), true);
    await tap('#compose-grok-effort [data-effort="high"]');
    await tap('#compose-chatgpt-speed [data-service-tier="priority"]');
    if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2] + '-model.png') });
    await tap('#compose-model-close');
    await page.waitForFunction(() => document.getElementById('compose-model-sheet').hidden);
    await tap('#compose-send');
    await waitVisible('#chat-screen');
    // Exercise the chat picker with real pointer clicks, with the creation form dismissed.
    await tap('#compose-close');
    console.log('mobile empty creation completed');
    assert.equal(await page.$('#mirror-btn, #mirror-sheet'), null, 'Execution has no separate page');
    assert.equal(await page.$('.linger-archive'), null, 'Full history viewer is removed from mobile');
    assert.equal(await page.evaluate(() => typeof window.lingerMirrorArchive), 'undefined');
    for(let i=0;i<60 && requests.filter(r=>r.route==='/api/mirror/subscribe').length<2;i++) await new Promise(resolve=>setTimeout(resolve,50));
    assert.ok(requests.filter(r => r.route === '/api/mirror/subscribe').length >= 2, 'Failed first mirror subscription is retried');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.model, 'Model B');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.effort, 'high');
    assert.deepEqual(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.modelParams, [{ id: 'serviceTier', value: 'priority' }]);
    assert.equal(requests.filter(r => r.route === '/api/reply').length, 0);
    // Existing-session model picker is visible and writes the correct session.
    await tap('#model-peek');
    await waitVisible('#session-model-sheet');
    await page.waitForSelector('#session-model-body [data-model="Model A"]');
    const assertUnifiedPicker = async (allModels = true) => {
      const layout = await page.evaluate(all => {
        const menu = document.getElementById('session-model-sheet');
        const rect = menu.getBoundingClientRect();
        const body = document.getElementById('session-model-body');
        const list = menu.querySelector('.session-model-options');
        const buttons = body.querySelectorAll(all ? 'button' : '[data-effort], [data-param]');
        const visible = Array.from(buttons).every(button => {
          const r = button.getBoundingClientRect();
          const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          return r.top >= rect.top && r.bottom <= rect.bottom && r.left >= rect.left && r.right <= rect.right &&
            (hit === button || button.contains(hit));
        });
        return { visible, inViewport: rect.top >= 0 && rect.left >= 0 && rect.right <= innerWidth && rect.bottom <= innerHeight,
          scrolled: body.scrollTop, listScrolls: list.scrollHeight > list.clientHeight,
          models: body.querySelectorAll('[data-model]').length,
          efforts: body.querySelectorAll('[data-effort]').length,
          speeds: body.querySelectorAll('[data-param="serviceTier"]').length };
      }, allModels);
      assert.equal(layout.visible, true, JSON.stringify(layout));
      assert.equal(layout.inViewport, true, JSON.stringify(layout));
      assert.equal(layout.scrolled, 0, 'All three sections visible immediately');
      assert.equal(layout.efforts, 5); assert.equal(layout.speeds, 2);
      return layout;
    };
    assert.equal((await assertUnifiedPicker()).models, 8);
    if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2] + '-session-model.png') });
    await page.setViewport({ width: 320, height: 568, isMobile: true });
    await tap('#session-model-close'); await tap('#model-peek');
    await page.waitForSelector('#session-model-body [data-model="Model A"]');
    await assertUnifiedPicker();
    await tap('#session-model-close');
    models.push(...Array.from({ length: 24 }, (_, i) => ({ id: 'extra-' + i, label: 'Extra model ' + i, efforts: [], params: [] })));
    await tap('#model-peek');
    await page.waitForSelector('#session-model-body [data-model="extra-23"]');
    assert.equal((await assertUnifiedPicker(false)).listScrolls, true, 'Only the long model list needs scrolling');
    await page.locator('#session-model-body [data-model="extra-23"]').click();
    await page.waitForFunction(() => {
      const button = document.querySelector('#session-model-body [data-model="extra-23"]');
      return button?.classList.contains('on') && !button.disabled;
    });
    assert.equal(await page.$eval('#session-model-sheet', el => el.hidden), false, 'Switching models keeps all settings open');
    await page.locator('#session-model-body [data-model="Model B"]').click();
    await page.waitForSelector('#session-model-body [data-effort]');
    await tap('#session-model-close');
    models.splice(8);
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await tap('#model-peek');
    await page.waitForFunction(() => document.querySelectorAll('#session-model-body [data-model]').length === 8);
    const readsBeforePicker = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    assert.ok(readsBeforePicker >= 2, 'Opening the ChatGPT picker requests fresh desktop truth even after chat-open loading');
    await tap('#session-model-body [data-model="Model A"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.startsWith('Model A'));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').at(-1).body.sessionId, 'chatgpt-created-1');
    await tap('#session-model-body [data-effort="high"]');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-effort="high"]').classList.contains('on'));
    assert.equal(await page.$eval('#session-model-sheet', el => el.hidden), false, 'Changing effort keeps the picker open');
    await tap('#session-model-body [data-param="serviceTier"][data-value="priority"]');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-param="serviceTier"][data-value="priority"]').classList.contains('on'));
    assert.equal(await page.$eval('#session-model-sheet', el => el.hidden), false, 'Changing speed keeps the picker open');
    const saved = requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').at(-1).body;
    assert.equal(saved.effort, 'high');
    assert.deepEqual(saved.modelParams, [{ id: 'serviceTier', value: 'priority' }]);
    assert.equal(await page.$eval('#session-model-note', el => el.textContent), '已在 ChatGPT 客户端生效');
    assert.equal(await page.$eval('#session-model-body', el => el.textContent.includes('1.5x') && !el.textContent.includes('2x')), true);
    // An external desktop edit beats a warm phone snapshot and saved preferences.
    await tap('#session-model-close');
    desktopSelections.set('chatgpt-created-1', { model: 'Model B', effort: 'low', serviceTier: 'standard' });
    const readsBeforeReopen = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    await tap('#model-peek');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-model="Model B"]')?.classList.contains('on') &&
      document.querySelector('#session-model-body [data-effort="low"]')?.classList.contains('on') &&
      document.querySelector('#session-model-body [data-value="standard"]')?.classList.contains('on'));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length,
      readsBeforeReopen + 1, 'Reopening a warm ChatGPT picker rereads the desktop after an external edit');
    // Deferred and failed application must not claim that the desktop changed.
    modelSaveMode = 'pending';
    await tap('#session-model-body [data-effort="high"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('待同步'));
    assert.equal(await page.$eval('#session-model-note', el => el.textContent.includes('尚未应用到客户端')), true);
    assert.equal(desktopSelections.get('chatgpt-created-1').effort, 'low');
    const postsBeforeFailure = requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length;
    modelSaveMode = 'failed';
    await tap('#session-model-body [data-param="serviceTier"][data-value="priority"]');
    await page.waitForFunction(() => Array.from(document.querySelectorAll('.toast')).some(el => el.textContent.includes('fixture desktop rejected settings')));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length, postsBeforeFailure + 1);
    assert.equal(await page.$eval('#session-model-body [data-value="standard"]', el => el.classList.contains('on')), true);
    assert.equal(desktopSelections.get('chatgpt-created-1').serviceTier, 'standard');
    modelSaveMode = 'applied';
    await tap('#session-model-body [data-param="serviceTier"][data-value="priority"]');
    await page.waitForFunction(() => !document.getElementById('model-peek').textContent.includes('待同步') &&
      document.querySelector('#session-model-body [data-value="priority"]')?.classList.contains('on'));
    // Warm settings remain usable during refresh; reopening shares its GET.
    await tap('#session-model-close');
    modelReadDelay = 700;
    const staleRead = page.waitForResponse(response => response.url().includes('/api/session-model?') && response.request().method() === 'GET');
    await tap('#model-peek');
    assert.ok(await page.$$eval('#session-model-body button', buttons => buttons.some(button => !button.disabled)),
      'Warm picker opens immediately while desktop truth refreshes');
    const readsInFlight = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    const postsBeforeRead = requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length;
    await tap('#session-model-close');
    modelReadDelay = 0;
    await tap('#model-peek');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-model="Model B"]'));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length, readsInFlight,
      'Reopening shares the in-flight read');
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length, postsBeforeRead,
      'Loading and reopening do not save any stale choice');
    modelSaveDelay = 450;
    await page.type('#input', 'use newly selected model');
    await tap('#session-model-body [data-model="Model A"]');
    assert.equal(await page.$eval('#send-btn', el => el.disabled), true, 'Wait for settings to save before sending');
    assert.equal(await page.$eval('#session-model-body [data-effort="high"]', el => el.disabled), false);
    await tap('#session-model-body [data-effort="high"]');
    await tap('#session-model-body [data-value="priority"]');
    await tap('#send-btn');
    assert.equal(requests.filter(r => r.route === '/api/reply').length, 0, 'No send can race a settings save');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.startsWith('Model A') &&
      !document.getElementById('send-btn').disabled);
    await staleRead;
    assert.equal(await page.$eval('#session-model-body [data-model="Model A"]', el => el.classList.contains('on')), true,
      'A stale GET cannot restore the selection saved after it started');
    assert.equal(desktopSelections.get('chatgpt-created-1').effort, 'high', 'Rapid effort choice is saved');
    assert.equal(desktopSelections.get('chatgpt-created-1').serviceTier, 'priority', 'Rapid speed choice is saved');
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length, postsBeforeRead + 2,
      'Rapid settings are combined and serialized');
    modelReadDelay = modelSaveDelay = 0;
    await tap('#session-model-close');
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'use newly selected model');
    assert.equal(sessions.find(s => s.id === 'chatgpt-created-1').preferredModel, 'Model A');
    assert.equal(requests.filter(r => r.route === '/api/reply').length, 1);
    console.log('mobile session model changed');
    await tap('#back-btn');
    await waitVisible('#list-screen');
    const readsBeforeReturn = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    await tap('.session-item[data-session-id="chatgpt-created-1"]');
    await waitVisible('#chat-screen');
    const returnPickerRead = page.waitForResponse(response=>new URL(response.url()).pathname==='/api/session-model'&&response.request().method()==='GET');
    await tap('#model-peek');
    await returnPickerRead;
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-model="Model A"]')?.classList.contains('on'));
    assert.ok(requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length > readsBeforeReturn,
      'Returning to a session and opening its picker verifies the desktop again');
    await tap('#session-model-close');
    modelSelectionDisabled = true;
    await tap('#model-peek');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-model="Model A"]')?.disabled);
    assert.equal(await page.$$eval('#session-model-body [data-model]', buttons => buttons.every(button => button.disabled)), true,
      'Desktop model-selection restrictions remain disabled on the phone');
    assert.equal(await page.$eval('#session-model-body [data-effort="high"]', button => button.disabled), false,
      'A model-selection restriction does not disable a supported effort control');
    assert.equal(await page.$eval('#session-model-body [data-value="priority"]', button => button.disabled), false);
    modelSelectionDisabled = false;
    await tap('#session-model-close');
    await tap('#back-btn');
    await waitVisible('#list-screen');
    // A new compose sheet uses the fresh desktop default over remembered phone settings.
    Object.assign(desktopDefaults, { model: 'Model A', effort: 'low', serviceTier: 'standard' });
    await openCompose();
    assert.equal(await page.$eval('#compose-grok-model-peek', el => el.textContent.includes('Model A') && !el.textContent.includes('1.5x') && !el.textContent.includes('高')), true);
    await page.type('#compose-grok-text', 'mobile first prompt');
    await tap('#compose-send');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'mobile first prompt');
    assert.equal(requests.filter(r => r.route === '/api/reply').at(-1).body.text, 'mobile first prompt');
    assert.equal(requests.filter(r => r.route === '/api/reply').at(-1).body.sessionId, 'chatgpt-created-2');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.model, 'Model A');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.effort, 'low');
    assert.deepEqual(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.modelParams,
      [{ id: 'serviceTier', value: 'standard' }]);
    console.log('mobile first prompt sent');
    await tap('#back-btn');
    await waitVisible('#list-screen');
    // A rejected first send remains in that session's draft for retry.
    failReply = true;
    await openCompose();
    await page.type('#compose-grok-text', 'retry me');
    await (await page.$('#compose-attach-input')).uploadFile(path.join(__dirname, '../frontend/assets/linger-icon.png'));
    await page.waitForSelector('#compose-grok-attach-strip .attach-chip');
    await tap('#compose-send');
    await page.waitForFunction(() => document.getElementById('input').value === 'retry me');
    assert.equal(await page.$eval('#attach-strip', el => el.hidden), false);
    assert.equal(requests.filter(r => r.route === '/api/reply').at(-1).body.images.length, 1);
    assert.equal(sessions.length, 4);
    await tap('#back-btn');
    await waitVisible('#list-screen');
    // Group exact MCP identities by authoritative conversation cwd, never by a
    // shared bridge process path. Both waiting projects must have a group head.
    for (const [id, project] of [['mcp-101-1', 'project-one'], ['mcp-202-1', 'project-two']]) {
      sessions.push({ id, platform: 'chatgpt', workspace: 'C:/' + project, workspaceSource: 'authoritative',
        title: project, messages: [], lastTs: Date.now(), messageCount: 0 });
      waiting[id] = { status: 'waitingUser', label: '等待回复', since: Date.now() };
    }
    push();
    await page.waitForFunction(() => Array.from(document.querySelectorAll('.group-head .group-name'))
      .some(el => el.textContent === 'project-one') && Array.from(document.querySelectorAll('.group-head .group-name'))
      .some(el => el.textContent === 'project-two'));
    await tap('#quota-bar .quota-icon');
    quota = { primary: { usedPercent: 0, windowDurationMins: 300 }, updatedAt: Date.now() };
    push();
    await page.waitForFunction(() => document.getElementById('quota-bar').textContent.includes('5 小时剩余100%'));
    quota = { primary: { usedPercent: 88 }, error: 'fixture quota timeout', updatedAt: Date.now() };
    push();
    await page.waitForFunction(() => document.getElementById('quota-bar').textContent.includes('上次成功读取的数据'));
    assert.match(await page.$eval('#quota-bar .quota-icon',el=>el.getAttribute('aria-label')),/剩余 12%/);
    assert.equal(await page.$eval('#quota-bar',el=>el.classList.contains('error')),true);
    quota = { primary: { usedPercent: 80 }, updatedAt: Date.now() };
    push();
    await page.waitForFunction(() => document.getElementById('quota-bar').classList.contains('high'));
    assert.match(await page.$eval('#quota-bar .quota-icon',el=>el.getAttribute('aria-label')),/剩余 20%/);
    quota = { primary: { usedPercent: 100 }, updatedAt: Date.now() };
    push();
    await page.waitForFunction(() => document.querySelector('#quota-bar .quota-icon').getAttribute('aria-label').includes('剩余 0%'));
    assert.equal(await page.$eval('#quota-bar',el=>el.classList.contains('full')),true);
    quota = { primary: { usedPercent: null } };
    push();
    await page.waitForFunction(() => document.querySelector('#quota-bar .quota-row').textContent.includes('—'));
    assert.ok(!(await page.$eval('#quota-bar', el => el.textContent)).includes('99%'));
    await tap('#quota-bar .quota-icon');
    await page.waitForFunction(() => !(history.state && history.state.view));
    await tap('.session-item[data-session-id="mcp-101-1"]');
    await waitVisible('#chat-screen');
    assert.equal(await page.$('#mirror-btn, #mirror-sheet, #mirror-toggle'), null);
    assert.equal(await page.$('#chat-mirror-controls'), null, 'Duplicate mirror controls are removed');
    for(let i=0;i<60 && !requests.some(r=>r.route==='/api/mirror/subscribe'&&r.body.composerId==='mcp-101-1');i++) await new Promise(resolve=>setTimeout(resolve,50));
    assert.ok(requests.some(r => r.route === '/api/mirror/subscribe' && r.body.composerId === 'mcp-101-1'));
    // An offline MCP conversation remains sendable with its original identity.
    failReply = false;
    delete waiting['mcp-101-1'];
    push();
    const beforeCreate = requests.filter(r => r.route === '/api/chatgpt/create').length;
    await page.type('#input', 'continue offline original chat');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'continue offline original chat');
    assert.equal(requests.filter(r => r.route === '/api/reply').at(-1).body.sessionId, 'mcp-101-1');
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, beforeCreate);
    assert.equal(sessions.find(s => s.id === 'mcp-101-1').messages.at(-1).body, 'continue offline original chat');
    // Group creation must retain the selected project while another thread is
    // replying. A double tap must create only one draft, with its first message
    // queued exactly once until the backend reports delivery.
    await tap('#back-btn');
    await waitVisible('#list-screen');
    waiting['chatgpt-existing'] = { status: 'replying', label: '回复中', since: Date.now() };
    push();
    const createsBeforeQueue = requests.filter(r => r.route === '/api/chatgpt/create').length;
    // The shared launch animation briefly disables every group + button.
    await page.waitForFunction(() => !document.getElementById('compose-btn').disabled &&
      Array.from(document.querySelectorAll('.group-add')).every(button => !button.disabled));
    await page.$$eval('.group-head', heads => heads.find(head =>
      head.querySelector('.group-name')?.textContent === 'project-two').querySelector('.group-add').click());
    await waitVisible('#compose-sheet');
    await page.waitForFunction(() => !document.getElementById('compose-send').disabled);
    await page.type('#compose-grok-text', 'first message queued while busy');
    const queuedImagePath = path.join(__dirname, '../frontend/assets/linger-icon.png');
    await (await page.$('#compose-attach-input')).uploadFile(queuedImagePath);
    await page.waitForSelector('#compose-grok-attach-strip .attach-chip');
    queueReply = true;
    await page.$eval('#compose-send', button => { button.click(); button.click(); });
    await waitVisible('#chat-screen');
    await page.waitForFunction(() => document.getElementById('outbox').textContent.includes('first message queued while busy'));
    const queuedRequest = requests.filter(r => r.route === '/api/reply').at(-1);
    const queuedId = queuedRequest.body.sessionId;
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, createsBeforeQueue + 1);
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').at(-1).body.cwd, 'C:/project-two');
    assert.equal(queuedRequest.body.queue, true);
    assert.equal(queuedRequest.body.images.length, 1);
    assert.equal(queuedRequest.body.images[0].mimeType, 'image/png');
    assert.deepEqual(Buffer.from(queuedRequest.body.images[0].data, 'base64'), fs.readFileSync(queuedImagePath));
    assert.equal(sessions.find(s => s.id === queuedId).messages.length, 0, 'Queued first message is not shown as delivered');
    assert.equal(outboxes[queuedId].length, 1);
    assert.deepEqual(outboxes[queuedId][0].images, queuedRequest.body.images);
    assert.equal(waiting['chatgpt-existing'].status, 'replying');
    queueReply = false;
    const delivered = outboxes[queuedId].shift();
    const queuedSession = sessions.find(s => s.id === queuedId);
    queuedSession.title = delivered.text;
    const deliveredImage = delivered.images[0];
    queuedSession.messages.push({ id: 'delivered-first', role: 'user',
      body: '![' + deliveredImage.name + '](data:' + deliveredImage.mimeType + ';base64,' + deliveredImage.data + ')\n\n' + delivered.text,
      ts: Date.now() });
    queuedSession.messageCount = 1;
    push();
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'first message queued while busy' &&
      document.getElementById('outbox').hidden);
    await page.waitForSelector('#messages img.md-image');
    assert.equal(await page.$eval('#messages img.md-image', img => img.getAttribute('src')),
      'data:image/png;base64,' + queuedRequest.body.images[0].data);
    assert.equal(requests.filter(r => r.route === '/api/reply' && r.body.sessionId === queuedId).length, 1);
    assert.equal(requests.filter(r => r.route === '/api/chatgpt/create').length, createsBeforeQueue + 1);
    // A legacy/polled queue receipt may omit position. Keep the queued message
    // and give truthful feedback without rendering "第 undefined 位".
    queueReply = 'missing-position';
    await page.type('#input', 'queued followup with a legacy receipt');
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('toast').textContent.includes('已排队'));
    assert.equal(await page.$eval('#toast', node => node.textContent.includes('undefined')), false);
    await page.waitForFunction(() => document.getElementById('outbox').textContent.includes('queued followup with a legacy receipt'));
    assert.equal(outboxes[queuedId].length, 1);
    queueReply = false;
    outboxes[queuedId] = [];
    push();

    // Background picker failures must neither spam toasts nor block sending.
    await tap('#back-btn');
    await waitVisible('#list-screen');
    sessions.push({ id: 'chatgpt-reconnect-probe', platform: 'chatgpt', title: 'Reconnect probe',
      workspace: 'C:/project', messages: [], lastTs: Date.now(), messageCount: 0 });
    failModelRead = true;
    push();
    await page.waitForSelector('.session-item[data-session-id="chatgpt-reconnect-probe"]');
    const failedRead = page.waitForResponse(response => response.url().includes('/api/session-model?') &&
      response.url().includes('chatgpt-reconnect-probe'));
    await tap('.session-item[data-session-id="chatgpt-reconnect-probe"]');
    await failedRead;
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await page.$$eval('.toast', nodes => nodes.some(n => n.textContent.includes('fixture model reconnecting'))), false);
    await tap('#model-peek');
    await page.waitForFunction(() => Array.from(document.querySelectorAll('.toast')).some(n => n.textContent.includes('fixture model reconnecting')));
    await tap('#session-model-close');
    await page.type('#input', 'preserve and retry after HTTP failure');
    failReply = 'http';
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('input').value === 'preserve and retry after HTTP failure' &&
      Array.from(document.querySelectorAll('.toast')).some(n => n.textContent.includes('本次提问未发送')));
    assert.equal(sessions.at(-1).messages.length, 0);
    failReply = failModelRead = false;
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'preserve and retry after HTTP failure');
    assert.equal(sessions.at(-1).messages.length, 1);
    // A delayed image send survives a lost initial ack and a lost status reply.
    receiptMode = 'accepted';
    await page.type('#input', 'recover delayed relay receipt');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await (await page.$('#attach-input')).uploadFile(path.join(__dirname, '../frontend/assets/linger-icon.png'));
    await page.waitForSelector('#attach-strip:not([hidden])');
    const beforeReceipt = requests.filter(r => r.route === '/api/reply').length;
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'recover delayed relay receipt', { timeout: 12000 });
    assert.equal(requests.filter(r => r.route === '/api/reply').length, beforeReceipt + 1);
    const receipt = [...sendReceipts.values()].at(-1);
    assert.equal(receipt.polls, 3);
    assert.equal(receipt.body.images.length, 1);
    assert.equal(await page.$eval('#input', node => node.value), '');
    assert.equal(await page.$eval('#toast', node => node.hidden || !node.textContent.includes('desktop did not answer')), true);
    receiptMode = 'rejected';
    await page.type('#input', 'restore on confirmed receipt failure');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('input').value === 'restore on confirmed receipt failure', { timeout: 12000 });
    await page.waitForFunction(() => document.getElementById('toast').textContent.includes('fixture receipt rejected'));
    await page.$eval('#input', node => { node.value = ''; node.dispatchEvent(new Event('input', { bubbles: true })); });
    receiptMode = 'unknown';
    await page.type('#input', 'ambiguous receipt must not restore draft');
    await page.waitForFunction(() => !document.getElementById('send-btn').disabled);
    await tap('#send-btn');
    await page.waitForFunction(() => document.getElementById('toast').textContent.includes('发送结果尚未确认'));
    assert.equal(await page.$eval('#input', node => node.value), '');
    receiptMode = '';
    // New group draft: use capabilities immediately, never the old selection.
    sessions.push({ id: 'chatgpt-group-fresh', platform: 'chatgpt', title: 'Fresh group draft',
      workspace: 'C:/fresh-group', messages: [], messageCount: 0, lastTs: Date.now() });
    modelReadDelay = 2000;
    for (const entry of streams.values()) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
    await tap('#back-btn');
    await waitVisible('#list-screen');
    await page.waitForSelector('.session-item[data-session-id="chatgpt-group-fresh"]');
    await tap('.session-item[data-session-id="chatgpt-group-fresh"]');
    await tap('#model-peek');
    await page.waitForSelector('#session-model-body [data-model="Model B"]', { timeout: 1000 });
    assert.equal(await page.$$eval('#session-model-body [data-model].on', rows => rows.length), 0,
      'A new draft cannot inherit another thread selection');
    await tap('#session-model-body [data-model="Model B"]');
    await page.waitForFunction(() => document.querySelector('#session-model-body [data-model="Model B"]')?.classList.contains('on'));
    await page.waitForFunction(() => document.getElementById('session-model-sheet').getAttribute('aria-busy') !== 'true');
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').at(-1).body.sessionId, 'chatgpt-group-fresh');
    await new Promise(resolve => setTimeout(resolve, 2100));
    assert.equal(await page.$eval('#session-model-body [data-model="Model B"]', button => button.classList.contains('on')), true,
      'Delayed first GET cannot overwrite a cached-directory choice');
    modelReadDelay = 0;
    await tap('#session-model-close');
    sessions.push({ id: 'chatgpt-recorded', platform: 'chatgpt', title: 'Recorded MCP settings',
      messages: [], lastTs: Date.now() });
    desktopSelections.set('chatgpt-recorded', { model: 'Model A', effort: 'high', serviceTier: '' });
    for (const entry of streams.values()) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
    await tap('#back-btn');
    await page.waitForSelector('.session-item[data-session-id="chatgpt-recorded"]');
    await tap('.session-item[data-session-id="chatgpt-recorded"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('Model A · 高'));
    const recordedChip = await page.$eval('#model-peek', el => el.textContent);
    assert.ok(!/沿用|待同步|Fast/.test(recordedChip), 'Recorded settings display their model and effort without a pending change or borrowed speed');
    assert.ok(recordedChip.includes('速度未确认'), 'Unknown recorded speed is visible without selecting a default');
    for (const [tier, label] of [['priority', 'Fast'], ['standard', '标准速度']]) {
      desktopSelections.set('chatgpt-recorded', { model: 'Model A', effort: 'high', serviceTier: tier });
      await tap('#model-peek');
      await page.waitForFunction(text => document.getElementById('model-peek').textContent.includes(text), {}, label);
      await tap('#session-model-close');
    }
    desktopSelections.set('chatgpt-recorded', { model: 'default', effort: '', serviceTier: 'priority' });
    await tap('#model-peek');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent === '默认');
    await tap('#session-model-close');
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST' && r.body.sessionId === 'chatgpt-recorded').length, 0);
    // Unconfirmed saved settings are not an outstanding sync request.
    sessions.push({ id: 'chatgpt-unconfirmed', platform: 'chatgpt', title: 'Unconfirmed saved settings',
      messages: [], lastTs: Date.now() });
    push();
    await tap('#back-btn');
    await page.waitForSelector('.session-item[data-session-id="chatgpt-unconfirmed"]');
    await tap('.session-item[data-session-id="chatgpt-unconfirmed"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('Model A'));
    assert.equal(await page.$eval('#model-peek', el => el.textContent.includes('待同步')), false,
      'applied:false with pending:false must not invent a pending sync');
    // A saved pending choice must reconcile without reopening the picker or sending again.
    await tap('#model-peek');
    await page.waitForSelector('#session-model-body [data-effort="high"]');
    modelSaveMode = 'pending';
    await tap('#session-model-body [data-effort="high"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('待同步') &&
      document.getElementById('session-model-sheet').getAttribute('aria-busy') !== 'true');
    await tap('#session-model-close');
    const recoveryPosts = requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length;
    failModelRead = true;
    await page.waitForResponse(response => response.url().includes('/api/session-model?') && response.request().method() === 'GET');
    assert.equal(await page.$eval('#model-peek', el => el.textContent.includes('待同步')), true,
      'A failed background read preserves pending intent');
    failModelRead = false;
    desktopSelections.set('chatgpt-unconfirmed', pendingSelections.get('chatgpt-unconfirmed'));
    pendingSelections.delete('chatgpt-unconfirmed');
    unconfirmedSnapshot = false;
    await page.waitForFunction(() => !document.getElementById('model-peek').textContent.includes('待同步'));
    assert.equal(await page.$eval('#model-peek', el => el.textContent.includes('高')), true);
    assert.equal(await page.$eval('#session-model-sheet', el => el.hidden), true, 'Recovery keeps the picker closed');
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'POST').length, recoveryPosts,
      'Recovery only reads; it never reapplies settings');
    // Backgrounded pages pause rechecks and resume immediately on visibility.
    await tap('#model-peek');
    await page.waitForSelector('#session-model-body [data-effort="low"]');
    await tap('#session-model-body [data-effort="low"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('待同步') &&
      document.getElementById('session-model-sheet').getAttribute('aria-busy') !== 'true');
    await page.evaluate(() => {
      Object.defineProperty(document, 'hidden', { configurable: true, value: true });
      document.dispatchEvent(new Event('visibilitychange'));
    });
    const hiddenReads = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    await new Promise(resolve => setTimeout(resolve, 1700));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length, hiddenReads,
      'Hidden phone pages do not keep polling model settings');
    desktopSelections.set('chatgpt-unconfirmed', pendingSelections.get('chatgpt-unconfirmed'));
    pendingSelections.delete('chatgpt-unconfirmed');
    await page.evaluate(() => {
      delete document.hidden;
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await page.waitForFunction(() => !document.getElementById('model-peek').textContent.includes('待同步') &&
      document.querySelector('#session-model-body [data-effort="low"]')?.classList.contains('on'));
    assert.equal(await page.$eval('#session-model-note', el => el.textContent), '已在 ChatGPT 客户端生效');
    // Leaving a pending session cancels its timer and cannot change another chip.
    await tap('#session-model-body [data-effort="high"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent.includes('待同步') &&
      document.getElementById('session-model-sheet').getAttribute('aria-busy') !== 'true');
    await tap('#session-model-close');
    await tap('#back-btn');
    const leftReads = requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length;
    await new Promise(resolve => setTimeout(resolve, 1700));
    assert.equal(requests.filter(r => r.route === '/api/session-model' && r.method === 'GET').length, leftReads,
      'Leaving the session cancels pending rechecks');
    await tap('.session-item[data-session-id="chatgpt-recorded"]');
    await page.waitForFunction(() => document.getElementById('model-peek').textContent === '默认');
    modelSaveMode = 'applied';
    if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2]) });
    assert.deepEqual(errors, []);
    console.log('ChatGPT mobile smoke passed: live 1.5x speed, desktop refresh/defaults/restrictions, no stale actions, applied/pending/failed settings, pending auto-recovery/retry/visibility/cleanup, GET/save race, create/send, failed image draft, quota, project groups, queued delivery, MCP mirror, no page errors.');
  } catch (error) {
    if (page && process.argv[2] && !process.argv[2].startsWith('--')) await page.screenshot({ path: path.resolve(process.argv[2] + '-error.png') }).catch(() => {});
    console.error('mobile diagnostics', JSON.stringify({ errors, recentRequests: requests.slice(-12).map(r => ({
      route: r.route, method: r.method, body: { ...r.body, images: r.body.images?.length },
    })) }));
    throw error;
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(() => {
  for (const entry of streams.values()) entry.res.end();
  server.close();
  server.closeAllConnections();
});
