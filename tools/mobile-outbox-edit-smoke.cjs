// Shipped phone assets, isolated HTTP/SSE; no native window or model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const runtime = require('./decision-test-runtime.cjs');
const useWebkit = process.argv.includes('--webkit');
const engine = useWebkit ? 'webkit' : 'chromium';
const output = path.resolve(process.env.LINGER_OUTBOX_EDIT_OUTPUT || '.linger-recon/mobile-outbox-edit' + (useWebkit ? '/webkit' : ''));
const sid = 'chatgpt-outbox-edit', other = 'chatgpt-outbox-other';
const streams = new Map(), sockets = new Set(), calls = [], results = [], errors = [], deferredHolds = new Set();
let resources, browser, queues, waiting, delayHold = false, lastTs = 0;
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const queued = (id, text) => ({ id, requestId: 'delivery-' + id, deliveryId: 'delivery-' + id,
  text, status: 'queued', imageCount: 1, ts: 1 });
function snapshot(view) {
  const messages = [{ id: 'history', role: 'assistant', body: '队列编辑测试', ts: 1 }];
  const sessions = [sid, other].map(id => ({ id, platform: 'chatgpt', title: id,
    workspace: 'C:/fixture/outbox-edit', messageCount: 1, lastMessage: messages[0], lastRole: 'assistant', lastTs: 1 }));
  const fronts = Object.fromEntries(sessions.filter(row => waiting).map(row => [row.id,
    { sessionId: row.id, requestId: 'wait-' + row.id, pendingCount: 1, followups: [], parked: false }]));
  return { sessions, viewSessionId: view || null,
    activeSession: view ? { ...sessions.find(row => row.id === view), messages } : null,
    waitSnapshot: { activeSessionId: view || null, front: fronts[view] || null,
      pendingWaits: fronts[view] ? [fronts[view]] : [], sessionFronts: fronts,
      sessionQueueCounts: Object.fromEntries(Object.keys(fronts).map(id => [id, 1])),
      sessionRuntimeStatuses: Object.fromEntries(sessions.map(row => [row.id,
        { status: waiting ? 'waitingUser' : 'replying', label: waiting ? '等待回复' : '回复中', since: 1 }])) },
    bridgeConnected: true, chatgptPortUp: true, composerLive: {},
    busyAuto: { sessions: {}, sent: {}, pending: [] }, outbox: queues.get(view) || [],
    outboxCounts: Object.fromEntries([...queues].filter(([, rows]) => rows.length).map(([id, rows]) => [id, rows.length])),
    ts: (lastTs = Math.max(Date.now(), lastTs + 1)) };
}
function push(view) {
  for (const [res, entry] of streams) if (!res.destroyed)
    res.write('event: state\ndata: ' + JSON.stringify(snapshot(view === undefined ? entry.view : view)) + '\n\n');
}
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture');
    let raw = ''; for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    const json = data => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
    if (url.pathname.startsWith('/api/')) calls.push({ route: url.pathname, method: req.method,
      view: url.searchParams.get('view'), query: Object.fromEntries(url.searchParams), body });
    if (url.pathname === '/api/connection') return json({ ok: true, userId: 'fixture-user',
      workspaceId: 'outbox-edit-fixture', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
      const entry = { client: url.searchParams.get('client'), view: url.searchParams.get('view') };
      streams.set(res, entry); res.on('close', () => streams.delete(res));
      res.write('event: state\ndata: ' + JSON.stringify(snapshot(entry.view)) + '\n\n'); return;
    }
    if (url.pathname === '/api/view') {
      for (const entry of streams.values()) if (entry.client === url.searchParams.get('client')) entry.view = body.sessionId;
      return json(body.includeFrame ? { ok: true, frame: snapshot(body.sessionId) } : { ok: true });
    }
    if (url.pathname === '/api/state') return json(snapshot(url.searchParams.get('view')));
    if (url.pathname === '/api/outbox/hold') {
      if (delayHold) {
        delayHold = false;
        const held = { finish: () => { deferredHolds.delete(held); json({ ok: true, holding: false }); } };
        deferredHolds.add(held); res.on('close', () => deferredHolds.delete(held)); return;
      }
      return json({ ok: true, holding: !!queues.get(body.sessionId)?.some(row => row.id === body.id) });
    }
    if (url.pathname === '/api/outbox/update') {
      const row = queues.get(body.sessionId)?.find(row => row.id === body.id);
      if (row) row.text = body.text;
      push(); return json({ ok: true, updated: !!row, delivered: false });
    }
    if (url.pathname === '/api/reply-status') {
      const requestId = url.searchParams.get('requestId'), sessionId = url.searchParams.get('sessionId');
      queues.set(sessionId, (queues.get(sessionId) || []).filter(row => row.requestId !== requestId));
      return json({ ok: true, accepted: true, requestId });
    }
    if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], params: [], commands: [], clients: [], steps: [], order: [] });
    const file = resources.get(url.pathname === '/' ? '/index.html' : url.pathname);
    if (!file) { res.statusCode = 404; return res.end(); }
    res.setHeader('Content-Type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
    res.end(fs.readFileSync(file));
  } catch (error) { errors.push(error.message); if (!res.destroyed) { res.statusCode = 500; res.end(); } }
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
const editor = '#outbox .outbox-edit textarea';
async function eventually(predicate, message) {
  const until = Date.now() + 6000;
  while (!predicate()) { assert.ok(Date.now() < until, message); await pause(20); }
}
async function checkEditor(page, label) {
  assert.deepEqual(await page.evaluate(selector => {
    const area = document.querySelector(selector);
    return { same: area === window.__queueEditor, connected: !!area?.isConnected,
      focused: document.activeElement === area, draft: area?.value,
      selection: area ? [area.selectionStart, area.selectionEnd, area.selectionDirection] : null,
      blurs: window.__queueBlurs };
  }, editor), { same: true, connected: true, focused: true, draft: '编辑中的中文草稿 🐦\n第二行',
    selection: [2, 6, 'backward'], blurs: 0 }, label);
}
async function scenario(width) {
  queues = new Map([[sid, [queued('first', '原始队列正文'), queued('second', '第二条')]]]); waiting = false;
  const context = useWebkit
    ? await browser.newContext({ isMobile: true, hasTouch: true, serviceWorkers: 'block' })
    : await browser.createBrowserContext();
  const page = await context.newPage();
  if (useWebkit) {
    page.setViewport = ({ width, height }) => page.setViewportSize({ width, height });
    page.evaluateOnNewDocument = (fn, arg) => context.addInitScript(fn, arg);
  }
  page.on('pageerror', error => errors.push(error.message)); page.setDefaultTimeout(8000);
  await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
  await page.evaluateOnNewDocument(width => {
    const scope = 'linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'outbox-edit-fixture']) + '.';
    localStorage.setItem(scope + 'linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem(scope + 'linger.mobile.statusFilter.v1', 'all');
    localStorage.setItem('linger.mobile.theme.v1', width === 390 ? 'light' : 'dark');
  }, width);
  try {
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item[data-session-id="' + sid + '"]');
    await page.$eval('.session-item[data-session-id="' + sid + '"]', node => node.click());
    await page.waitForSelector('#outbox [data-outbox-id="first"]');
    // Opening a replying chat selects that filter; All keeps this scenario in
    // the chat when the agent returns instead of exercising auto-navigation.
    await page.$eval('#status-filter [data-status="all"]', node => node.click());
    const begin = async (id = 'first') => {
      await page.$eval('#outbox [data-outbox-id="' + id + '"] .outbox-remove', node => node.click());
      await page.waitForSelector(editor);
      await page.$eval(editor, area => {
        window.__queueEditor = area; window.__queueBlurs = 0;
        area.addEventListener('blur', () => window.__queueBlurs++);
        area.focus(); area.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
        area.value = '编辑中的中文草稿 🐦\n第二行';
        area.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true }));
        area.setSelectionRange(2, 6, 'backward');
      });
    };
    await begin();
    const before = calls.filter(call => call.route === '/api/state').length;
    await eventually(() => calls.filter(call => call.route === '/api/state').length > before, 'Natural two-second list-only poll arrives');
    await pause(150);
    await checkEditor(page, 'List-only polling must not clear the edit or close the keyboard');
    push(); await pause(100);
    await checkEditor(page, 'Full SSE detail must retain the same editor and selection');
    queues.get(sid).push(queued('third', '新加入的队列消息')); push();
    await page.waitForSelector('#outbox [data-outbox-id="third"]');
    await checkEditor(page, 'Appending another message cannot detach an IME editor');
    waiting = true; push();
    await page.waitForFunction(() => document.querySelector('#outbox .outbox-save')?.textContent === '保存并对接');
    await checkEditor(page, 'A new wait updates actions without replacing the editor');
    await page.screenshot({ path: path.join(output, width + '-editing.png') });
    await page.$eval(editor, area => area.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true })));
    await page.$eval('#outbox .outbox-edit .outbox-save', node => node.click());
    await page.waitForFunction(() => !document.querySelector('#outbox textarea'));
    assert.equal(queues.get(sid)[0].text, '编辑中的中文草稿 🐦\n第二行');
    assert.equal(queues.get(sid)[0].imageCount, 1, 'Saving preserves attachments');
    assert.equal(calls.filter(call => call.route === '/api/outbox/update').at(-1).body.flush, true, 'Save uses the current wait state');
    await begin();
    await page.$eval('#outbox .outbox-edit .outbox-remove', node => node.click());
    await page.waitForFunction(() => !document.querySelector('#outbox textarea'));
    assert.equal(queues.get(sid)[0].text, '编辑中的中文草稿 🐦\n第二行', 'Cancel leaves the saved body intact');
    delayHold = true; await begin();
    await eventually(() => deferredHolds.size > 0, 'The first edit hold is delayed');
    await page.$eval('#outbox .outbox-edit .outbox-remove', node => node.click());
    await page.waitForFunction(() => !document.querySelector('#outbox textarea'));
    await begin();
    for (const held of [...deferredHolds]) held.finish();
    await pause(100);
    await checkEditor(page, 'A late failed hold from a cancelled edit cannot close its replacement');
    queues.get(sid).splice(1, 1); push();
    await page.waitForFunction(() => document.querySelectorAll('#outbox .outbox-item').length === 2);
    await checkEditor(page, 'Removing a sibling retains the active editor');
    queues.get(sid)[0].status = 'sending'; push();
    await page.waitForFunction(() => !document.querySelector('#outbox textarea'));
    assert.equal(await page.$eval('#outbox [data-outbox-id="first"] .outbox-remove', node => node.disabled), true,
      'A confirmed in-flight item cannot remain editable');
    queues.get(sid)[0].status = 'queued'; push();
    await page.waitForFunction(() => !document.querySelector('#outbox [data-outbox-id="first"] .outbox-remove').disabled);
    await begin();
    queues.get(sid)[0].status = 'unknown'; push();
    await page.waitForFunction(() => !document.querySelector('#outbox textarea'));
    assert.equal(await page.$eval('#outbox [data-outbox-id="first"] .outbox-remove', node => node.textContent), '核对状态');
    push(null); await pause(100);
    await page.$eval('#outbox [data-outbox-id="first"] .outbox-remove', node => node.click());
    await page.waitForFunction(() => !document.querySelector('#outbox [data-outbox-id="first"]'));
    assert.equal(await page.$$('#outbox [data-outbox-id="third"]').then(nodes => nodes.length), 1,
      'Accepted receipt removes only its original intent after a list-only refresh');
    const receipt = calls.filter(call => call.route === '/api/reply-status').at(-1);
    assert.equal(receipt.method, 'GET', 'Receipt reconciliation does not submit a new reply');
    assert.equal(receipt.query.requestId, 'delivery-first', 'Reconciliation keeps the original delivery ID');
    await begin('third');
    queues.set(sid, []); push(null);
    await page.waitForFunction(() => document.getElementById('outbox').hidden);
    push(); await pause(100);
    assert.equal(await page.$eval('#outbox', node => node.hidden), true, 'Confirmed empty queue cannot resurrect an editor');
    assert.equal(calls.some(call => call.route === '/api/reply'), false, 'Editing never sends a new model prompt');
    results.push({ width, polling: 'list-only', stableEditor: true, compositionAndSelection: true,
      append: true, waitTransition: true, save: true, cancel: true, staleHoldIgnored: true,
      siblingRemoval: true, inFlightEditBlocked: true, unknownEditBlocked: true,
      receiptReconciliation: true, confirmedRemoval: true });
  } catch (error) {
    await page.screenshot({ path: path.join(output, width + '-failure.png') }).catch(() => {}); throw error;
  } finally { await context.close(); }
}
(async () => {
  fs.mkdirSync(output, { recursive: true });
  resources = (await import('../relay/phone-shell.mjs')).phoneSourceFiles();
  if (process.env.LINGER_MOBILE_APP_PATH) resources.set('/app.js', process.env.LINGER_MOBILE_APP_PATH);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = useWebkit
      ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || (process.platform === 'win32'
        ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright')).webkit.launch({ headless: true })
      : await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true });
    for (const width of [390, 320, 430]) await scenario(width);
    assert.deepEqual(errors, []);
    const report = { ok: true, engine, results, errors, modelPromptsSent: 0, nativeViewportChanged: false, physicalPhoneTest: false };
    fs.writeFileSync(path.join(output, 'result.json'), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    await browser?.close();
    for (const res of streams.keys()) res.destroy();
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
