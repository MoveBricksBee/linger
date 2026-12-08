// Real browser regressions for OPEN-but-stalled SSE and history-independent status.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const http = require('node:http'), vm = require('node:vm'), crypto = require('node:crypto');
const runtime = require('./decision-test-runtime.cjs');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP_PATH || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const caseName = process.argv.find(arg => arg.startsWith('--case='))?.slice(7);
const useWebkit = process.argv.includes('--webkit');
const sid = 'chatgpt-freshness', sockets = new Set(), streams = new Set(), held = new Set();
let complete = false, holdHistory = false, browser, resources;
let queue = [];
const calls = [], results = [];
const stamp = () => Date.now();
function frame(view, outboxView = view) {
  const messages = [
    { id: 'question', role: 'user', body: 'Saved question', ts: 1 },
    { id: 'previous', role: 'assistant', body: 'Saved history', ts: 2 },
    ...(complete ? [{ id: 'answer', role: 'assistant', body: 'Completed answer\nFull attachment restored', ts: 3 }] : []),
  ];
  const session = { id: sid, platform: 'chatgpt', title: 'State freshness', workspace: 'C:/fixture',
    workspaceSource: 'authoritative', messageCount: messages.length,
    lastMessage: complete ? { ...messages.at(-1), body: 'Completed answer' } : messages.at(-1),
    lastRole: messages.at(-1).role, lastTs: messages.at(-1).ts };
  const front = complete ? { sessionId: sid, requestId: 'new-wait', pendingCount: 1,
    followups: ['Check result'], expiresAt: stamp() + 60000, parked: false } : null;
  return { sessions: [session], viewSessionId: view || null,
    activeSession: view === sid ? { ...session, messages } : null,
    waitSnapshot: { activeSessionId: view || null, front: view ? front : null,
      pendingWaits: view && front ? [front] : [], sessionFronts: front ? { [sid]: front } : {},
      sessionQueueCounts: front ? { [sid]: 1 } : {}, sessionRuntimeStatuses: {
        [sid]: { status: complete ? 'waitingUser' : 'replying', label: complete ? '等待回复' : '回复中', since: 1 },
      } }, bridgeConnected: true, chatgptPortUp: true, composerLive: {},
    busyAuto: { sessions: {}, sent: {}, pending: [] }, outboxSessionId: outboxView || null,
    outbox: outboxView === sid ? queue : [], outboxCounts: queue.length ? { [sid]: queue.length } : {}, ts: stamp() };
}
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture');
    let text = ''; for await (const chunk of req) text += chunk;
    const body = text ? JSON.parse(text) : {};
    const json = data => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
    if (url.pathname === '/api/connection') return json({ ok: true, userId: 'fixture-user',
      workspaceId: 'freshness-fixture', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
      res.flushHeaders(); streams.add(res); res.on('close', () => streams.delete(res));
      if (!holdHistory) res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
      return;
    }
    if (url.pathname === '/api/view' && !body.includeFrame) return json({ ok: true });
    if (url.pathname === '/api/reply') {
      calls.push({ route: url.pathname, requestId: body.requestId });
      queue = [{ id: body.requestId, requestId: body.requestId, text: body.text, imageCount: body.images?.length || 0, status: 'queued', ts: stamp() }];
      return json({ ok: true, queued: true, requestId: body.requestId, id: body.requestId, outboxTs: queue[0].ts });
    }
    if (url.pathname === '/api/view' || url.pathname === '/api/state') {
      const detail = url.pathname === '/api/view', view = detail ? body.sessionId : url.searchParams.get('view');
      const outboxView = view || url.searchParams.get('outboxView');
      const snapshot = frame(view, outboxView), data = detail ? { ok: true, frame: snapshot } : snapshot;
      calls.push({ route: url.pathname, view, outboxView, completed: complete });
      if (holdHistory && view === sid) {
        // A real 8 MiB attachment body whose final chunk has not arrived yet.
        snapshot.activeSession.messages[0].images = [{ mimeType: 'image/png', data: 'A'.repeat(8 * 1024 * 1024) }];
        const payload = JSON.stringify(data);
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.write(payload.slice(0, -1));
        const entry = { res, finish: () => { held.delete(entry); if (!res.destroyed) res.end(payload.slice(-1)); } };
        held.add(entry); res.on('close', () => held.delete(entry));
        return;
      }
      return json(data);
    }
    if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], params: [], commands: [], clients: [], steps: [], order: [] });
    const route = url.pathname === '/' ? '/index.html' : url.pathname;
    if (route === '/app.js') {
      res.setHeader('Content-Type', 'text/javascript');
      return res.end(source.replace('window.lingerStartMobile = async function (context) {',
        'window.lingerStartMobile = async function (context) { globalThis.__testContext = context;'));
    }
    const file = resources.get(route);
    if (!file) { res.statusCode = 404; return res.end(); }
    res.setHeader('Content-Type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
    res.end(fs.readFileSync(file));
  } catch (error) { if (!res.destroyed) { res.statusCode = 500; res.end(JSON.stringify({ error: error.message })); } }
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
async function pageFixture() {
  const viewport = { width: 390, height: 844 };
  const context = useWebkit ? await browser.newContext({ viewport, isMobile: true, hasTouch: true, serviceWorkers: 'block' })
    : await browser.createBrowserContext();
  const page = await context.newPage(), errors = [];
  page.on('pageerror', error => errors.push(error.message)); page.setDefaultTimeout(10000);
  const seed = () => {
    const scope = JSON.stringify([location.origin, 'fixture-user', 'freshness-fixture']);
    localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem('linger.partition.' + scope + '.linger.mobile.statusFilter.v1', 'all');
  };
  if (useWebkit) await context.addInitScript(seed);
  else {
    await page.setViewport({ ...viewport, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(seed);
  }
  await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.session-item[data-session-id="' + sid + '"]');
  await page.waitForFunction(() => !!__testContext.hooks);
  return { context, page, errors };
}
function waitForWaitingStatus(page, timeout) {
  const waiting = id => document.querySelector('.session-item[data-session-id="' + id + '"]').textContent.includes('等待回复');
  return useWebkit ? page.waitForFunction(waiting, sid, { timeout }) : page.waitForFunction(waiting, { timeout }, sid);
}
async function freshness() {
  complete = false; holdHistory = false; calls.length = 0;
  const { context, page, errors } = await pageFixture();
  const pings = setInterval(() => {
    for (const stream of streams) if (!stream.destroyed) stream.write('event: ping\ndata: {}\n\n');
  }, 100);
  try {
    const before = calls.filter(row => row.route === '/api/state').length;
    complete = true; const began = stamp();
    // No error event, focus/online/visibility event or new SSE state frame.
    await waitForWaitingStatus(page, 4500);
    const polls = calls.filter(row => row.route === '/api/state').slice(before);
    assert.ok(polls.length > 0, 'An OPEN but silent stream cannot suppress reconciliation forever');
    assert.ok(polls.every(row => !row.view), 'Fallback state is list-only');
    assert.deepEqual(errors, []);
    results.push({ case: 'stalled-stream', recoveredWithinMs: stamp() - began,
      withoutLifecycleOrStateEvent: true, keepaliveDoesNotMaskStateStall: true });
  } finally { clearInterval(pings); await context.close(); }
}
async function healthy() {
  complete = false; holdHistory = false; calls.length = 0;
  const { context, page, errors } = await pageFixture();
  const updates = setInterval(() => {
    for (const stream of streams) if (!stream.destroyed) stream.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
  }, 300);
  try {
    const before = calls.filter(row => row.route === '/api/state').length;
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 3400)));
    assert.equal(calls.filter(row => row.route === '/api/state').length, before,
      'Recent SSE state frames keep healthy polling quiet');
    assert.deepEqual(errors, []); results.push({ case: 'healthy-stream', unnecessaryStateReads: 0 });
  } finally { clearInterval(updates); await context.close(); }
}
async function history() {
  complete = false; holdHistory = false; calls.length = 0;
  const { context, page, errors } = await pageFixture();
  try {
    holdHistory = true;
    await page.$eval('.session-item[data-session-id="' + sid + '"]', node => node.click());
    await page.waitForFunction(() => !document.getElementById('chat-loading').hidden);
    for (let i = 0; held.size === 0 && i < 100; i++) await new Promise(resolve => setTimeout(resolve, 10));
    assert.ok(held.size, 'Full history has started and is deliberately stalled');
    // Opening a replying row selects its status filter. Choose All so this
    // scenario keeps reading the detail instead of the normal auto-return.
    await page.$eval('#status-filter [data-status="all"]', node => node.click());
    complete = true; const before = calls.length, began = stamp();
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    await waitForWaitingStatus(page, 1500);
    const recoveryMs = stamp() - began;
    assert.ok(calls.slice(before).some(row => row.route === '/api/state' && !row.view), 'Foreground asks for status without full history');
    assert.ok(!calls.slice(before).some(row => row.route === '/api/state' && row.view), 'No duplicate multi-megabyte state read');
    assert.ok(held.size > 0, 'Status paints before the history body has finished');
    assert.equal(await page.$eval('#chat-loading', node => node.hidden), false, 'Summary does not pretend history is loaded');
    assert.equal(await page.$eval('#wait-bar', node => node.hidden), false, 'New wait is usable before history loads');
    for (const entry of [...held]) entry.finish();
    holdHistory = false;
    await page.waitForFunction(() => document.getElementById('messages').textContent.includes('Saved history')
      && document.getElementById('chat-loading').hidden);
    await page.waitForFunction(() => document.getElementById('messages').textContent.includes('Full attachment restored'));
    assert.match(await page.$eval('#messages', node => node.textContent), /Completed answer/,
      'Latest list reply is combined with late historical messages');
    assert.match(await page.$eval('.session-item[data-session-id="' + sid + '"]', node => node.textContent), /等待回复/,
      'Old transcript cannot roll status back to replying');
    assert.deepEqual(errors, []);
    results.push({ case: 'lightweight-state', recoveredWithinMs: recoveryMs, historyBytes: 8 * 1024 * 1024,
      statusPrecedesHistory: true, fullBodyFetchedAfterPreview: true, lateTranscriptKeptWithoutStateRollback: true });
  } finally { for (const entry of [...held]) entry.finish(); await context.close(); }
}
async function queuedHistory() {
  complete = false; holdHistory = false; calls.length = 0;
  queue = [{ id: 'first', text: 'Queued while replying', status: 'queued', imageCount: 1, ts: 1 }];
  const { context, page, errors } = await pageFixture();
  const pushList = () => {
    for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
  };
  try {
    holdHistory = true;
    const started = stamp();
    const immediate = await page.$eval('.session-item[data-session-id="' + sid + '"]', node => {
      node.click();
      const box = document.getElementById('outbox');
      const bounds = box.getBoundingClientRect();
      return !box.hidden && bounds.height > 0 && bounds.top >= 0 && bounds.bottom <= innerHeight &&
        box.textContent.includes('排队中 1 条');
    });
    assert.ok(immediate, 'The known queue count must paint in the same click that opens the session');
    await page.waitForSelector('#outbox [data-outbox-id="first"]', { visible: true, timeout: 1500 });
    const textMs = stamp() - started;
    assert.match(await page.$eval('#outbox .outbox-text', el => el.textContent), /Queued while replying.*图片/);
    assert.ok(calls.some(row => row.route === '/api/state' && !row.view && row.outboxView === sid));
    for (let i = 0; !held.size && i < 100; i++) await new Promise(resolve => setTimeout(resolve, 10));
    assert.ok(held.size > 0, 'Queue body renders while the 8 MiB history response is still held');
    queue = []; pushList();
    await page.waitForFunction(() => document.getElementById('outbox').hidden);
    queue = [{ id: 'second', text: 'Arrived from another tab', status: 'queued', ts: 2 }]; pushList();
    await page.waitForSelector('#outbox [data-outbox-id="second"]', { visible: true, timeout: 1500 });
    holdHistory = false;
    for (const entry of [...held]) entry.finish();
    await page.waitForFunction(() => document.getElementById('messages').textContent.includes('Saved history'));
    assert.deepEqual(await page.$$eval('#outbox .outbox-item', rows => rows.map(row => row.dataset.outboxId)), ['second'],
      'Late history with the old queue cannot resurrect its original head');
    assert.deepEqual(errors, []);
    results.push({ case: 'queued-history', countOnOpen: true, textWithinMs: textMs, historyBytes: 8 * 1024 * 1024 });
  } finally {
    queue = []; holdHistory = false;
    for (const entry of [...held]) entry.finish();
    await context.close();
  }
}
async function queuedSend() {
  complete = false; holdHistory = false; queue = []; calls.length = 0;
  const { context, page, errors } = await pageFixture();
  try {
    await page.$eval('.session-item[data-session-id="' + sid + '"]', node => node.click());
    await page.waitForFunction(() => document.getElementById('messages').textContent.includes('Saved history'));
    const prompt = 'Show this queued reply at tap time';
    await page.evaluate(prompt => {
      const ctx = window.__testContext, prepare = ctx.prepareSubmission;
      ctx.prepareSubmission = (...args) => new Promise((resolve, reject) => {
        window.finishPrepare = ok => ok ? resolve(prepare(...args)) : reject(Error('fixture storage failure'));
      });
      const input = document.getElementById('input');
      input.value = prompt; input.dispatchEvent(new Event('input', { bubbles: true }));
      const image = atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=');
      const files = new DataTransfer();
      files.items.add(new File([Uint8Array.from(image, char => char.charCodeAt(0))], 'queue.png', { type: 'image/png' }));
      const picker = document.getElementById('attach-input');
      picker.files = files.files; picker.dispatchEvent(new Event('change', { bubbles: true }));
    }, prompt);
    await page.waitForSelector('#attach-strip img');
    const tap = () => page.$eval('#send-btn', button => {
      button.click();
      const box = document.getElementById('outbox'), row = box.querySelector('.outbox-item');
      return !box.hidden && row?.textContent.includes(document.getElementById('input').value) && row.textContent.includes('图片') &&
        row.querySelectorAll('button:disabled').length === 2;
    });
    assert.equal(await tap(), true, 'Sending paints a locked queue preview before IndexedDB resolves');
    assert.equal(await page.$eval('#input', input => input.value), prompt);
    assert.equal(calls.filter(row => row.route === '/api/reply').length, 0);
    await page.evaluate(() => { window.finishPrepare(false); });
    await page.waitForFunction(() => document.getElementById('outbox').hidden && !document.getElementById('send-btn').disabled);
    assert.equal(await page.$eval('#input', input => input.value), prompt, 'Storage failure preserves the draft');
    assert.equal(await page.$$eval('#attach-strip img', images => images.length), 1, 'The original attachment stays in the draft');
    assert.equal(await tap(), true);
    const earlierList = frame(null);
    earlierList.sessions[0].title = 'State before enqueue';
    holdHistory = true;
    await page.evaluate(() => { window.finishPrepare(true); });
    await page.waitForFunction(() => document.getElementById('input').value === '' &&
      !!document.querySelector('#outbox .outbox-item button:not(:disabled)'));
    for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(earlierList) + '\n\n');
    await page.waitForFunction(() => document.querySelector('.session-item')?.textContent.includes('State before enqueue'));
    assert.equal(await page.$$eval('#outbox .outbox-item', rows => rows.length), 1, 'A late zero cannot hide an acknowledged queue item');
    for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame(sid)) + '\n\n');
    await page.waitForFunction(() => !document.querySelector('.session-item')?.textContent.includes('State before enqueue'));
    assert.equal(await page.$$eval('#outbox .outbox-item', rows => rows.length), 1, 'ACK and SSE share one row');
    assert.equal(calls.filter(row => row.route === '/api/reply').length, 1);
    assert.equal(queue[0].imageCount, 1);
    assert.deepEqual(errors, []);
    results.push({ case: 'queued-send', previewOnTap: true, draftPreservedOnFailure: true, submissions: 1 });
  } finally {
    queue = []; holdHistory = false;
    for (const entry of [...held]) entry.finish();
    await context.close();
  }
}
async function policy() {
  const start = source.indexOf('  let stateProbeInFlight ='), end = source.indexOf('\n  function ensureStatePoll()', start);
  assert.ok(start > 0 && end > start);
  let now = 100000;
  const requests = [], applied = [];
  const g = { authDead: false, context: { stopped: false }, document: { hidden: false }, decisionNeedsRefresh: false,
    es: { readyState: 1 }, EventSource: { OPEN: 1 }, frame: { waitSnapshot: { sessionRuntimeStatuses: { s: { status: 'replying' } } } },
    view: sid, transcriptErrorFor: '', viewRequest: null, AbortController,
    Date: class extends Date { static now() { return now; } },
    probeFails: 0, offlineToasted: false, everConnected: true, withAuth: x => x,
    fetch: async url => { requests.push(url); return { ok: true, status: 200, json: async () => ({}) }; },
    setTimeout: () => 1, clearTimeout() {}, $: () => null,
    applyStateFrame: data => { applied.push(data); vm.runInContext('lastStateSnapshotAt = Date.now()', g); },
    requestViewFrame: async () => {}, showAuthDead() {}, showToast() {}, setConn() {}, revealConn() {},
  };
  vm.createContext(g); vm.runInContext(source.slice(start, end) + '\nthis.probe = probeState;', g);
  await g.probe(); assert.equal(requests.length, 1, 'A stale OPEN connection triggers a read');
  assert.equal(requests[0], '/api/state?outboxView=' + sid, 'State refresh reads the visible queue without requesting the transcript');
  await g.probe(); assert.equal(requests.length, 1, 'Recent state suppresses redundant healthy polling');
  now += 1000; await g.probe(); assert.equal(requests.length, 1, 'Brief gaps between healthy state events are tolerated');
  now += 1000; await g.probe(); assert.equal(requests.length, 2, 'Replying state is reconciled promptly');
  g.frame.waitSnapshot.sessionRuntimeStatuses.s.status = 'waitingUser';
  now += 3000; await g.probe(); assert.equal(requests.length, 2, 'Idle sessions use a slower bound');
  now += 15000; await g.probe(); assert.equal(requests.length, 3, 'Idle OPEN connections also have a finite freshness bound');
  g.document.hidden = true; now += 20000; await g.probe(); assert.equal(requests.length, 3, 'Background polls pause');
  await g.probe(true); assert.equal(requests.length, 4, 'Explicit refresh remains available');
  const tsStart = source.indexOf('function lingerMobileStateFrameTs('), tsEnd = source.indexOf('\nfunction lingerMobileTranscriptCount(', tsStart);
  const mergeStart = source.indexOf('  function mergeRuntimeStatusesFromFrame('), mergeEnd = source.indexOf('\n  function requestViewFrame(', mergeStart);
  assert.ok(tsStart >= 0 && tsEnd > tsStart && mergeStart > 0 && mergeEnd > mergeStart);
  vm.runInContext(source.slice(tsStart, tsEnd) + source.slice(mergeStart, mergeEnd), g);
  g.frame = { ts: 20, waitSnapshot: { sessionRuntimeStatuses: { s: { status: 'waitingUser' } } } };
  const oldFrame = { ts: 10, waitSnapshot: { sessionRuntimeStatuses: { s: { status: 'replying' } } } };
  g.lateFrame = oldFrame;
  assert.equal(vm.runInContext('mergeRuntimeStatusesFromFrame(lateFrame)', g), false,
    'Cancelled/switched detail replies cannot merge stale statuses');
  assert.equal(g.frame.waitSnapshot.sessionRuntimeStatuses.s.status, 'waitingUser');
  g.lateFrame = { ts: 30, waitSnapshot: { sessionRuntimeStatuses: { s: { status: 'replying' } } } };
  assert.equal(vm.runInContext('mergeRuntimeStatusesFromFrame(lateFrame)', g), true);
  assert.equal(g.frame.ts, 30, 'A newer partial status merge advances its timestamp');
  const queueStart = source.indexOf('  function outboxRequestId('), queueEnd = source.indexOf('  async function startOutboxEdit(');
  g.frame = { outboxCounts: { [sid]: 1 }, ts: 30 };
  g.outboxSnapshots = new Map(); g.waitOf = () => ({ front: {} });
  vm.runInContext(source.slice(queueStart, queueEnd), g);
  g.rememberQueuedReply(sid, { id: 'second', requestId: 'second' }, { outboxTs: 40, position: 2 });
  assert.equal(g.rememberedOutboxItems(sid)[0].position, 2, 'A receipt keeps its known place while earlier bodies are loading');
  assert.equal(g.outboxWaiting(), false, 'The second item cannot dock a missing head');
  g.rememberOutboxFrame({ outboxSessionId: 'other', outbox: [{ id: 'foreign' }], outboxCounts: { [sid]: 2 }, ts: 50 });
  assert.equal(g.rememberedOutboxItems(sid)[0].id, 'second', 'A late read from another view cannot replace the current queue');
  g.rememberOutboxFrame({ outboxSessionId: sid, outbox: [{ id: 'first' }, { id: 'second' }], outboxCounts: { [sid]: 2 }, ts: 60 });
  assert.equal(g.outboxWaiting(), true, 'The confirmed head can dock normally');
  results.push({ case: 'freshness-policy', passed: true });
}
(async () => {
  const { phoneSourceFiles } = await import('../relay/phone-shell.mjs'); resources = phoneSourceFiles();
  if (process.env.LINGER_MOBILE_INDEX_PATH) resources.set('/index.html', process.env.LINGER_MOBILE_INDEX_PATH);
  if (process.env.LINGER_MOBILE_CSS_PATH) resources.set('/app.css', process.env.LINGER_MOBILE_CSS_PATH);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    if (!caseName || caseName === 'policy') await policy();
    if (caseName !== 'policy') {
      browser = useWebkit
        ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || (process.platform === 'win32'
          ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright')).webkit.launch({ headless: true })
        : await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true,
          windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
      if (!caseName || caseName === 'stalled-stream') await freshness();
      if (!caseName || caseName === 'healthy-stream') await healthy();
      if (!caseName || caseName === 'lightweight-state') await history();
      if (!caseName || caseName === 'queued-history') await queuedHistory();
      if (!caseName || caseName === 'queued-send') await queuedSend();
    }
    console.log(JSON.stringify({ ok: true, engine: useWebkit ? 'webkit' : 'chromium', sourceHash: crypto.createHash('sha256').update(source).digest('hex'), results, physicalPhoneTest: false }));
  } finally {
    try { if (browser) await browser.close(); }
    finally { for (const socket of sockets) socket.destroy(); await new Promise(resolve => server.close(resolve)); }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
