'use strict';
// Real phone assets with an isolated history response and delayed live mirror.
// No desktop WebView, real conversation or model call is used.
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const engine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9) || 'chromium';
const out = path.resolve(process.env.LINGER_MOBILE_EXECUTION_ENTRY_OUT || path.resolve(__dirname, '../output/mobile-execution-entry-20261116'), engine);
const sid = 'chatgpt-execution-entry', other = 'chatgpt-execution-other', streams = new Set(), sockets = new Set();
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const errors = [], cases = [], requests = [], releases = new Set();
const resources = new Map(), assetHashes = {};
let files, browser, activePage, holdView = false, holdSubscribe = false, failView = false, failSubscribe = false, currentTurn = 1;
const longText = '完整执行说明 🦅 e\u0301\n'.repeat(2200) + 'EXECUTION_END';
const tool = (id, sequence) => ({ bubbleId: 'codex-item-' + id, kind: 'tool', status: 'completed', label: '检查 ' + id,
  detail: '执行完成', sequence, revision: 'r-' + sequence, facet: { type: 'chatgpt', activity: 'command', command: 'echo ' + id } });
function execution() {
  // Production archives retain byte/turn boundaries instead of user bodies.
  const rows = [tool('previous-turn', 1)];
  if (currentTurn === 1) {
    for (let i = 0; i < 251; i++) rows.push(tool('step-' + i, i + 3));
    rows.push({ bubbleId: 'codex-item-progress', kind: 'text', label: '回复', status: 'completed', detail: longText,
      revision: 'full-text-v1', _fullRevision: 'full-text-v1', sequence: 254, facet: { type: 'chatgpt', activity: 'text' } });
  } else rows.push(tool('new-turn-only', 3));
  for (const row of rows) row.facet.sourceTurnId = row.sequence < 2 ? 'old-turn' : 'turn-' + currentTurn;
  return { composerId: sid, steps: rows, order: rows.map(row => row.bubbleId), totalSteps: rows.length,
    archiveSnapshot: true, cursor: currentTurn * 1000, sourceGeneration: 'entry-source', turnStart: 2, turnId: 'turn-' + currentTurn, ts: Date.now() };
}
function frame(view) {
  const messages = [{ id: 'question-' + currentTurn, role: 'user', body: '检查执行过程 ' + currentTurn, ts: currentTurn * 2 },
    { id: 'answer-' + currentTurn, role: 'assistant', body: '正式回复 ' + currentTurn, ts: currentTurn * 2 + 1 }];
  const sessions = [{ id: sid, title: '执行过程首屏 ' + currentTurn, platform: 'chatgpt', messageCount: currentTurn * 2, messages },
    { id: other, title: '另一个会话', platform: 'chatgpt', messageCount: 1, messages: [{ id: 'other-answer', role: 'assistant', body: '其他会话正文', ts: 1 }] }];
  // Turn 2 has a different question/count, so stale execution must not be restored.
  if (currentTurn > 1) sessions[0].messages.unshift({ id: 'older-q', role: 'user', body: '旧提问', ts: 0 }, { id: 'older-a', role: 'assistant', body: '旧回答', ts: 1 });
  return { sessions: sessions.map(({ messages, ...meta }) => meta), activeSession: sessions.find(row => row.id === view) || null,
    viewSessionId: view || null, bridgeConnected: true, chatgptPortUp: true, composerLive: {}, ts: Date.now(),
    waitSnapshot: { pendingWaits: [], sessionRuntimeStatuses: { [sid]: { status: 'waitingUser', since: 1 }, [other]: { status: 'waitingUser', since: 1 } } } };
}
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture'); let raw = '';
    for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    const json = value => { if (!res.destroyed) { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); } };
    if (url.pathname === '/api/connection') return json({ ok: true, workspaceId: 'entry-fixture', userId: 'fixture-user', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/events') {
      requests.push({ route: url.pathname });
      res.writeHead(200, { 'content-type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
      return res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
    }
    if (url.pathname === '/api/view' || url.pathname === '/api/state') {
      const post = url.pathname === '/api/view', view = post ? body.sessionId : url.searchParams.get('view');
      if (post && !body.includeFrame) return json({ ok: true });
      if (post) assert.notEqual(body.historyFirst, true, 'A waiting turn requests its execution with the transcript');
      const include = post ? body.includeMirror : url.searchParams.get('includeMirror') === 'true';
      requests.push({ route: url.pathname, view, include, composer: post ? body.composerId : url.searchParams.get('composerId') });
      if (post && failView) { res.statusCode = 503; return json({ ok: false }); }
      const result = frame(view);
      if (include && view === sid) result.execution = execution();
      if (include && view === other) result.execution = { composerId: other, order: [], steps: [], totalSteps: 0 };
      if (holdView && view === sid) await new Promise(resolve => releases.add(resolve));
      return json(post ? { ok: true, frame: result } : result);
    }
    if (url.pathname === '/api/mirror/subscribe') {
      requests.push({ route: url.pathname, composer: body.composerId });
      if (holdSubscribe) await new Promise(resolve => releases.add(resolve));
      if (failSubscribe) return json({ ok: false, error: 'fixture subscription unavailable' });
      const full = execution(), rows = body.composerId === sid ? full.steps.slice(-7) : [];
      return json({ composerId: body.composerId, steps: rows, order: rows.map(row => row.bubbleId), totalSteps: rows.length });
    }
    if (url.pathname === '/api/mirror/archive') {
      if (body.kind === 'native') {
        const full = execution();
        return json({ ...full, steps: body.composerId !== sid || body.since >= full.cursor ? [] : full.steps,
          totalSteps: body.composerId === sid ? full.totalSteps : 0, reset: !body.since });
      }
      throw Error('Initial visible text must not need a body round trip');
    }
    if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], commands: [] });
    const asset = resources.get(url.pathname === '/' ? '/index.html' : url.pathname);
    if (!asset) { res.statusCode = 404; return res.end(); }
    res.setHeader('content-type', asset.type); res.end(asset.bytes);
  } catch (error) {
    // Leaving the view or closing the fixture can cancel a request as the server reads it.
    if (req.aborted && error.code === 'ECONNRESET') return;
    errors.push(error.message); if (!res.destroyed) { res.statusCode = 500; res.end(); }
  }
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
function release() { holdView = false; holdSubscribe = false; for (const resolve of releases) resolve(); releases.clear(); }
(async () => {
  files = (await import('../relay/phone-shell.mjs')).phoneSourceFiles();
  const app = process.argv.find(arg => arg.startsWith('--app='))?.slice(6);
  if (app) files.set('/app.js', path.resolve(app));
  for (const [route, file] of files) {
    const bytes = fs.readFileSync(file);
    resources.set(route, { bytes, type: file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.woff2') ? 'font/woff2' : file.endsWith('.png') ? 'image/png' : 'text/html' });
    assetHashes[route] = crypto.createHash('sha256').update(bytes).digest('hex');
  }
  fs.mkdirSync(out, { recursive: true });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  browser = engine === 'webkit'
    ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({ headless: true })
    : await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  for (const width of process.argv.includes('--one') ? [390] : [320, 390, 430]) {
    currentTurn = 1; holdView = false; holdSubscribe = true; failView = false; failSubscribe = false;
    const page = engine === 'webkit' ? await browser.newPage({serviceWorkers: 'block'}) : await browser.newPage();
    page.setDefaultTimeout(12000); page.on('pageerror', error => errors.push(error.message));
    if (engine === 'webkit') {
      page.setViewport = ({ width, height }) => page.setViewportSize({ width, height });
      page.evaluateOnNewDocument = (fn, arg) => page.addInitScript(fn, arg);
      const waitForFunction = page.waitForFunction.bind(page);
      page.waitForFunction = (fn, options, arg) => waitForFunction(fn, arg, options);
    }
    activePage = page;
    await page.setViewport({ width, height: 844, isMobile: true, hasTouch: false });
    await page.evaluateOnNewDocument(() => {
      const scope = JSON.stringify([location.origin, 'fixture-user', 'entry-fixture']);
      localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
      window.entryFrames = [];
      const sample = () => {
        const answer = document.querySelector('#messages [data-msg-id="answer-1"]');
        if (answer && !document.getElementById('chat-screen').hidden && !document.getElementById('chat-loading').classList.contains('is-cover')) window.entryFrames.push({
          title: document.querySelector('#turn-live:not([hidden]) .turn-live-title')?.textContent || '',
          ts: performance.now(),
        });
        requestAnimationFrame(sample);
      }; requestAnimationFrame(sample);
    });
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
    const tap = selector => page.$eval(selector, node => node.click());
    const enter = async () => { await page.waitForSelector('.session-item[data-session-id="' + sid + '"]'); await tap('.session-item[data-session-id="' + sid + '"]'); };
    const back = async () => { await tap('#back-btn'); await page.waitForSelector('#list-screen:not([hidden])'); };
    await enter(); await page.waitForSelector('#messages [data-msg-id="answer-1"]'); await pause(120);
    const first = await page.evaluate(() => window.entryFrames.slice());
    assert.ok(first.length, 'Captured the first actual transcript paint');
    assert.ok(first.every(row => row.title === '执行过程 · 252 步'), 'Reply and complete execution must appear in the same first paint: ' + JSON.stringify(first.slice(0, 3)));
    await tap('.turn-live-head');
    assert.equal((await page.$eval('#turn-live [data-step-id="codex-item-progress"] .turn-step-detail', node => node.textContent)).trim(), longText);
    release(); await pause(1800);
    assert.equal(await page.$eval('.turn-live-title', node => node.textContent), '执行过程 · 252 步', 'Late bounded live snapshot cannot shrink the complete turn');
    assert.ok((await page.evaluate(() => window.entryFrames)).every(row => row.title === '执行过程 · 252 步'), 'No replayed step growth after completion');
    await page.screenshot({ path: path.join(out, width + '-complete.png') });
    await back(); holdView = true; holdSubscribe = true;
    await page.evaluate(() => { window.entryFrames = []; });
    await enter(); await pause(150);
    const cachedFrames = await page.evaluate(() => window.entryFrames.slice());
    assert.ok(cachedFrames.length && cachedFrames.every(row => row.title === '执行过程 · 252 步'), 'Re-entry restores execution alongside cached transcript: ' + JSON.stringify(cachedFrames.slice(0, 3)));
    assert.equal(await page.$eval('.turn-live-title', node => node.textContent), '执行过程 · 252 步');
    failSubscribe = true; release(); await pause(300);
    assert.equal(await page.$eval('#turn-live', node => node.hidden), false, 'A failed live subscription retains loaded execution');
    const reconnectStart = requests.length;
    for (const stream of streams) stream.end();
    const reconnectDeadline = Date.now() + 7000;
    while (!(requests.slice(reconnectStart).some(row => row.route === '/api/events')
      && requests.slice(reconnectStart).some(row => row.route === '/api/mirror/subscribe')) && Date.now() < reconnectDeadline) await pause(20);
    await pause(100);
    assert.ok(requests.slice(reconnectStart).some(row => row.route === '/api/mirror/subscribe'), 'SSE reconnect re-registers the mirror');
    assert.ok(requests.slice(reconnectStart).some(row => row.route === '/api/events'), 'Observed an actual new SSE connection');
    assert.equal(await page.$eval('#turn-live:not([hidden]) .turn-live-title', node => node.textContent), '执行过程 · 252 步', 'Failed re-registration preserves the complete process');
    failSubscribe = false;
    await back(); currentTurn = 2; holdView = true; holdSubscribe = true;
    for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
    await page.waitForFunction(id => document.querySelector('.session-item[data-session-id="' + id + '"]')?.textContent.includes('执行过程首屏 2'), {}, sid);
    await enter(); await pause(80);
    assert.equal(await page.$eval('#turn-live', node => node.hidden), true, 'A newer question cannot reuse the preceding turn cache');
    release(); await page.waitForSelector('#messages [data-msg-id="answer-2"]');
    await page.waitForFunction(() => document.querySelector('.turn-live-title')?.textContent === '执行过程 · 1 步');
    await back(); failView = true; const fallbackStart = requests.length; await enter();
    const fallbackDeadline = Date.now() + 5000;
    while (!requests.slice(fallbackStart).some(row => row.route === '/api/state') && Date.now() < fallbackDeadline) await pause(10);
    await page.waitForFunction(() => document.getElementById('chat-loading').hidden);
    assert.ok(requests.slice(fallbackStart).some(row => row.route === '/api/state' && row.view === sid && row.include && row.composer === sid), 'GET recovery also requests the execution snapshot');
    await back(); failView = false; holdView = true; await enter(); await back();
    await tap('.session-item[data-session-id="' + other + '"]'); release();
    await page.waitForSelector('#messages [data-msg-id="other-answer"]'); await pause(250);
    assert.equal(await page.$eval('#turn-live', node => node.hidden), true, 'Late first-session data cannot appear in another session');
    cases.push({ width, firstPaintTitle: first[0].title, completeSteps: 252, cachedReentry: true, subscriptionFailure: true, reconnectFailure: true, newTurnIsolation: true, getRecovery: true, switchIsolation: true });
    console.log('PASS: ' + engine + ' ' + width + 'px first paint, full Unicode text, stable count, cached re-entry, failed subscription/reconnect, new question, GET recovery and session switch');
    await page.close();
  }
  assert.deepEqual(errors, []);
})().catch(async error => { console.error(error.stack); process.exitCode = 1;
  if (activePage && !activePage.isClosed()) await activePage.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
}).finally(async () => {
  release(); if (browser) await browser.close(); for (const stream of streams) stream.end(); for (const socket of sockets) socket.destroy();
  await new Promise(resolve => server.close(resolve));
  fs.writeFileSync(path.join(out, process.argv.some(arg => arg.startsWith('--app=')) ? 'baseline.json' : 'result.json'), JSON.stringify({ ok: !process.exitCode, engine, cases, errors, promptsSent: 0, assetHashes }, null, 2));
});
