// Real HTTP/SSE regression: sync remains usable through stream churn, while a
// real outage stays visible. This fixture never contacts an account or model.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const runtime = require('./decision-test-runtime.cjs');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP_PATH || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const htmlSource = process.env.LINGER_MOBILE_INDEX_PATH && fs.readFileSync(process.env.LINGER_MOBILE_INDEX_PATH, 'utf8');
const sid = 'chatgpt-connection-health', sockets = new Set(), streams = new Set(), timers = new Set(), results = [];
const only = process.argv.find(arg => arg.startsWith('--case='))?.slice(7);
const output = process.env.LINGER_CONNECTION_EVIDENCE;
let resources, browser, mode = 'flap', accepts = 0, stateReads = 0, complete = false;
function snapshot(view) {
  const messages = [{ id: 'q', role: 'user', body: 'Keep this question', ts: 1 },
    { id: 'a', role: 'assistant', body: 'Keep this saved answer', ts: 2 }];
  const session = { id: sid, platform: 'chatgpt', title: 'Connection health', workspace: 'C:/fixture',
    workspaceSource: 'authoritative', messageCount: messages.length, lastMessage: messages.at(-1), lastRole: 'assistant', lastTs: 2 };
  const front = { sessionId: sid, requestId: 'fixture-wait', pendingCount: 1, followups: [], expiresAt: Date.now() + 60000, parked: false };
  return { sessions: [session], viewSessionId: view || null, activeSession: view === sid ? { ...session, messages } : null,
    waitSnapshot: { activeSessionId: view || null, front: view ? front : null, pendingWaits: view ? [front] : [],
      sessionFronts: { [sid]: front }, sessionQueueCounts: { [sid]: 1 }, sessionRuntimeStatuses: {
        [sid]: { status: complete ? 'waitingUser' : 'replying', label: complete ? '等待回复' : '回复中', since: 1 } } },
    bridgeConnected: true, chatgptPortUp: true, composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [] },
    outbox: [], outboxCounts: {}, ts: Date.now() };
}
function later(fn, ms) { const timer = setTimeout(() => { timers.delete(timer); fn(); }, ms); timers.add(timer); return timer; }
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture');
    let text = ''; for await (const chunk of req) text += chunk;
    const body = text ? JSON.parse(text) : {};
    const json = data => { res.setHeader('Content-Type', 'application/json'); res.end(JSON.stringify(data)); };
    if (url.pathname === '/api/connection') return json({ ok: true, userId: 'fixture-user', workspaceId: 'connection-fixture',
      generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/events') {
      accepts++;
      if (mode === 'closed' || mode === 'offline') { res.statusCode = 503; return json({ ok: false }); }
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
      streams.add(res); res.on('close', () => streams.delete(res));
      res.write('retry: 1500\n\nevent: state\ndata: ' + JSON.stringify(snapshot(url.searchParams.get('view'))) + '\n\n');
      if (mode === 'flap') later(() => res.end(), 100);
      return;
    }
    if (url.pathname === '/api/state') {
      stateReads++;
      if (mode === 'offline') { res.statusCode = 503; return json({ ok: false }); }
      return json(snapshot(url.searchParams.get('view')));
    }
    if (url.pathname === '/api/view') return json(body.includeFrame ? { ok: true, frame: snapshot(body.sessionId) } : { ok: true });
    if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], params: [], commands: [], clients: [], steps: [], order: [] });
    const route = url.pathname === '/' ? '/index.html' : url.pathname;
    if (route === '/index.html' && htmlSource) { res.setHeader('Content-Type', 'text/html'); return res.end(htmlSource); }
    if (route === '/app.js') { res.setHeader('Content-Type', 'text/javascript'); return res.end(source); }
    const file = resources.get(route);
    if (!file) { res.statusCode = 404; return res.end(); }
    res.setHeader('Content-Type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : 'text/html');
    res.end(fs.readFileSync(file));
  } catch (error) { if (!res.destroyed) { res.statusCode = 500; res.end(JSON.stringify({ error: error.message })); } }
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
async function fixture(nextMode) {
  mode = nextMode; complete = false;
  const context = await browser.createBrowserContext(), page = await context.newPage(), errors = [];
  page.on('pageerror', error => errors.push(error.message)); page.setDefaultTimeout(8000);
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await page.evaluateOnNewDocument(() => {
    const scope = JSON.stringify([location.origin, 'fixture-user', 'connection-fixture']);
    localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
    localStorage.setItem('linger.partition.' + scope + '.linger.mobile.statusFilter.v1', 'all');
  });
  await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.session-item[data-session-id="' + sid + '"]');
  await page.$eval('.session-item[data-session-id="' + sid + '"]', node => node.click());
  await page.waitForFunction(() => document.getElementById('messages').textContent.includes('Keep this saved answer')
    && !document.getElementById('app').classList.contains('is-offline')
    && !document.getElementById('conn-inline-chat').classList.contains('show') && document.getElementById('flight-overlay').hidden)
    .catch(async error => {
      console.error(JSON.stringify(await page.evaluate(() => ({ messages: document.getElementById('messages').textContent,
        offline: document.getElementById('app').classList.contains('is-offline'), chip: document.getElementById('conn-inline-chat').className,
        flightHidden: document.getElementById('flight-overlay').hidden, title: document.getElementById('chat-title').textContent }))), errors);
      throw error;
    });
  return { context, page, errors };
}
async function streamChurn(nextMode) {
  const { context, page, errors } = await fixture('flap');
  try {
    const before = accepts, readsBefore = stateReads, history = await page.$eval('#messages', node => node.textContent);
    await page.evaluate(() => {
      window.__falseOffline = [];
      new MutationObserver(() => {
        if (document.getElementById('app').classList.contains('is-offline')
          || document.getElementById('conn-inline-chat').classList.contains('show')) window.__falseOffline.push(Date.now());
      }).observe(document.getElementById('app'), { attributes: true, subtree: true, attributeFilter: ['class'] });
    });
    mode = nextMode;
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 5200)));
    assert.ok(stateReads > readsBefore, 'HTTP fallback continues refreshing state');
    assert.ok(accepts >= before + 2, 'SSE reconnect remains active');
    assert.deepEqual(await page.evaluate(() => __falseOffline), [], 'Healthy HTTP fallback must never show reconnect or dim saved history');
    complete = true;
    await page.waitForFunction(() => document.querySelector('.session-item').textContent.includes('等待回复'), { timeout: 2200 });
    assert.equal(await page.$eval('#messages', node => node.textContent), history);
    assert.deepEqual(errors, []);
    if (output) await page.screenshot({ path: path.join(output, nextMode + '-http-healthy.png') });
    results.push({ case: nextMode, passed: true, reconnects: accepts - before, httpReads: stateReads - readsBefore });
  } finally { await context.close(); }
}
async function outage() {
  const { context, page, errors } = await fixture('healthy');
  try {
    const history = await page.$eval('#messages', node => node.textContent);
    mode = 'offline'; for (const stream of streams) stream.end();
    await page.waitForFunction(() => document.getElementById('app').classList.contains('is-offline')
      && document.getElementById('conn-inline-chat').classList.contains('show'), { timeout: 2500 });
    assert.equal(await page.$eval('#conn-inline-chat .conn-text', node => node.textContent), '正在重连…');
    assert.equal(await page.$('.linger-notice'), null, 'Background reconnect is already visible in the header');
    assert.equal(await page.$eval('#messages', node => node.textContent), history);
    assert.equal(await page.$eval('#flight-overlay', node => node.hidden), true);
    if (output) await page.screenshot({ path: path.join(output, 'confirmed-outage.png') });
    mode = 'closed'; complete = true;
    await page.waitForFunction(() => !document.getElementById('app').classList.contains('is-offline')
      && !document.getElementById('conn-inline-chat').classList.contains('show')
      && document.querySelector('.session-item').textContent.includes('等待回复'), { timeout: 2500 });
    assert.equal(await page.$eval('#messages', node => node.textContent), history);
    assert.deepEqual(errors, []);
    if (output) await page.screenshot({ path: path.join(output, 'http-only-recovery.png') });
    results.push({ case: 'outage-and-http-only-recovery', passed: true });
  } finally { await context.close(); }
}
async function foreground() {
  const { context, page, errors } = await fixture('healthy');
  try {
    const before = accepts, readsBefore = stateReads;
    await page.evaluate(() => {
      Object.defineProperty(document, 'hidden', { configurable: true, value: false });
      document.dispatchEvent(new Event('visibilitychange'));
      dispatchEvent(new Event('online'));
      dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    });
    await page.waitForFunction(() => !document.getElementById('app').classList.contains('is-offline'));
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 300)));
    assert.ok(stateReads > readsBefore, 'Lifecycle events still force an immediate state refresh');
    assert.equal(accepts, before, 'Healthy OPEN streams survive foreground, online and bfcache event bursts');
    await page.evaluate(() => {
      const realNow = Date.now; Date.now = () => realNow() + 30000;
      document.dispatchEvent(new Event('visibilitychange')); Date.now = realNow;
    });
    await page.waitForFunction(() => document.getElementById('flight-overlay').hidden);
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 300)));
    assert.ok(accepts > before, 'A stale OPEN stream is replaced on resume');
    assert.deepEqual(errors, []);
    results.push({ case: 'healthy-and-stale-foreground', passed: true });
  } finally { await context.close(); }
}
(async () => {
  if (output) fs.mkdirSync(output, { recursive: true });
  const { phoneSourceFiles } = await import('../relay/phone-shell.mjs'); resources = phoneSourceFiles();
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true,
      windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
    if (!only || only === 'flap') await streamChurn('flap');
    if (!only || only === 'closed') await streamChurn('closed');
    if (!only || only === 'outage') await outage();
    if (!only || only === 'foreground') await foreground();
    console.log(JSON.stringify({ ok: true, sourceHash: crypto.createHash('sha256').update(source).digest('hex'), results, physicalPhoneTest: false }));
  } finally {
    try { if (browser) await browser.close(); }
    finally { timers.forEach(clearTimeout); for (const socket of sockets) socket.destroy(); await new Promise(resolve => server.close(resolve)); }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
