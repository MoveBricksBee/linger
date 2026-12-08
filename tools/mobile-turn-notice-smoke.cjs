// Real phone UI with local SSE fixtures; never touches desktop state or sends prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const web = path.join(__dirname, '../src-tauri/src/mobile/web');
const streams = new Set(), writes = [], errors = [], results = [];
const first = 'chatgpt-returned', second = 'mcp-123-1', working = 'chatgpt-working';
let sessions, statuses, clock = Date.now(), serial = 0, page;
const wait = since => ({ status: 'waitingUser', label: '等待回复', since });
const replying = () => ({ status: 'replying', label: '回复中', since: clock });
function reset() {
  sessions = [
    { id: first, platform: 'chatgpt', title: 'Returned A', workspace: 'C:/returned-a' },
    { id: second, platform: 'chatgpt', title: 'Returned B', workspace: 'C:/returned-b' },
    { id: working, platform: 'chatgpt', title: 'Working', workspace: 'C:/working' },
    { id: 'cursor-returned', title: 'Cursor return', workspace: 'C:/cursor' },
    { id: 'grokbot-idle', platform: 'grok-bot', title: 'Idle Bot' },
  ].map(row => ({ pinned: false, messageCount: 0, messages: [], lastTs: clock,
    workspaceSource: 'authoritative', ...row }));
  statuses = { [first]: replying(), [second]: replying(), [working]: replying() };
}
function frame(view) {
  return { sessions, viewSessionId: view || null,
    activeSession: sessions.find(s => s.id === view) || null,
    waitSnapshot: { sessionRuntimeStatuses: statuses, sessionQueueCounts: {}, sessionFronts: {}, pendingWaits: [] },
    composerLive: {}, bridgeConnected: true, chatgptPortUp: true,
    busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] },
    outbox: [], outboxCounts: {}, fixtureSerial: serial, ts: ++clock };
}
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  let raw = ''; for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (url.pathname === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    const entry = { res, view: url.searchParams.get('view') };
    streams.add(entry); res.on('close', () => streams.delete(entry));
    res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
    return;
  }
  if (url.pathname === '/api/state') return json(frame(url.searchParams.get('view')));
  if (url.pathname === '/api/view') {
    for (const entry of streams) entry.view = body.sessionId;
    return json({ ok: true, frame: frame(body.sessionId) });
  }
  if (url.pathname.startsWith('/api/')) {
    if (req.method === 'POST' && /\/api\/(?:reply|stop|compose|decision|session-model|chatgpt\/create)$/.test(url.pathname)) writes.push(url.pathname);
    return json({ ok: true, commands: [], models: [], agents: [], steps: [], clients: [] });
  }
  const asset = url.pathname === '/icon.png' ? path.join(__dirname, '../frontend/assets/linger-icon.png')
    : url.pathname.startsWith('/format-assets/') ? path.join(__dirname, '../frontend/assets', path.basename(url.pathname))
    : url.pathname === '/artifacts.js' || url.pathname === '/artifacts.css' ? path.join(__dirname, '../frontend/assets/linger-' + path.basename(url.pathname))
    : url.pathname === '/mirror-history.js' ? path.join(__dirname, '../frontend/assets/linger-mirror-history.js')
    : path.join(web, url.pathname === '/' ? 'index.html' : url.pathname.slice(1));
  if (!fs.existsSync(asset) || !fs.statSync(asset).isFile()) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', asset.endsWith('.js') ? 'text/javascript' : asset.endsWith('.css') ? 'text/css' : asset.endsWith('.png') ? 'image/png' : 'text/html');
  res.end(fs.readFileSync(asset));
});
async function push() {
  serial++;
  for (const entry of streams) entry.res.write('event: state\ndata: ' + JSON.stringify(frame(entry.view)) + '\n\n');
  await page.waitForFunction(n => window.fixtureSerial >= n, {}, serial);
  await page.evaluate(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));
}
const shown = () => page.$eval('#turn-notice', el => el.classList.contains('show'));
const rows = () => page.$$eval('.session-item', els => els.map(el => el.dataset.sessionId));
const chip = () => page.$eval('#status-filter .on', el => el.dataset.status);
const tap = selector => page.$eval(selector, el => el.click());
async function start(browser, origin, filter = 'all', collapsed = [], engine = 'chatgpt') {
  page = await browser.newPage(); page.setDefaultTimeout(5000);
  page.on('pageerror', e => errors.push(e.message));
  await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  await page.evaluateOnNewDocument((filter, collapsed, engine) => {
    localStorage.clear();
    localStorage.setItem('linger.mobile.clientEngine.v1', engine);
    localStorage.setItem('linger.mobile.statusFilter.v1', filter);
    localStorage.setItem('linger.mobile.groupCollapsed.v1', JSON.stringify(collapsed));
    window.fixtureSerial = -1;
    const NativeEventSource = window.EventSource;
    window.EventSource = class extends NativeEventSource {
      constructor(...args) {
        super(...args);
        this.addEventListener('state', e => { window.fixtureSerial = JSON.parse(e.data).fixtureSerial; });
      }
    };
  }, filter, collapsed, engine);
  await page.goto(origin + '/#k=fixture', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.session-item');
  assert.equal(await shown(), false, 'The initial snapshot is silent');
}
async function run(name, fn) {
  reset();
  try { await fn(); results.push({ name, ok: true }); }
  catch (e) { results.push({ name, ok: false, error: e.message }); }
  finally { if (page) { await page.close(); page = null; } }
}
(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port;
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  try {
    await run('returned chat is visible while other chats keep replying', async () => {
      await start(browser, origin, 'replying', ['c:/returned-a', 'c:/returned-b']);
      statuses[first] = wait(clock + 100); await push();
      assert.equal(await shown(), true);
      assert.equal(await chip(), 'waitingUser', 'A completed chat must not remain hidden by 回复中');
      assert.ok((await rows()).includes(first), 'Expand the completed chat’s group when leaving 回复中');
      assert.equal(await page.$eval('.session-item[data-session-id="' + first + '"]', el => {
        const box = el.getBoundingClientRect(); return box.height > 0 && box.top >= 0 && box.bottom <= innerHeight;
      }), true, 'The returned row is visible in the phone viewport');
      assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem('linger.mobile.groupCollapsed.v1'))), ['c:/returned-b'],
        'Unrelated collapsed groups retain their preference');
      assert.equal(statuses[working].status, 'replying', 'Other ongoing chats keep their state');
      if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2]) });
    });
    await run('one notice per waiting round despite a missing status frame', async () => {
      await start(browser, origin);
      const turn = wait(clock + 100); statuses[first] = turn; await push();
      assert.equal(await shown(), true);
      await tap('#turn-notice'); await page.waitForSelector('#chat-screen:not([hidden])');
      await tap('#back-btn'); await page.waitForSelector('#list-screen:not([hidden])');
      assert.equal(await chip(), 'all', 'An already-visible target does not narrow 全部');
      delete statuses[first]; await push();
      statuses[first] = turn; await push();
      assert.equal(await shown(), false, 'Replaying a previously seen waiting round is silent');
      statuses[first] = replying(); await push();
      statuses[first] = wait(clock + 1000); await push();
      assert.equal(await shown(), true, 'The next real round still notifies');
    });
    await run('initial waits stay silent after reconnect-like gaps', async () => {
      statuses[first] = wait(clock + 100);
      await start(browser, origin);
      const turn = statuses[first]; delete statuses[first]; await push();
      statuses[first] = turn; await push();
      assert.equal(await shown(), false, 'An initial waiting round must not become a new event');
      statuses[first] = wait(clock + 1000); await push();
      assert.equal(await shown(), true, 'A later round is detected even without an intermediate replying frame');
    });
    await run('unopened notices expire when consumed and do not replay across status gaps', async () => {
      await start(browser, origin);
      const turn = wait(clock + 100); statuses[first] = turn; await push();
      assert.equal(await shown(), true);
      delete statuses[first]; await push();
      assert.equal(await shown(), false, 'A wait no longer present cannot leave a stale card');
      statuses[first] = turn; await push();
      assert.equal(await shown(), false, 'An unopened round also notifies only once');
      assert.equal(await page.$eval('#turn-badge', el => el.hidden), false, 'The unresolved round remains discoverable as unread');
    });
    await run('orphan statuses and idle-online bots cannot create phantom notices', async () => {
      await start(browser, origin);
      statuses['chatgpt-not-in-list'] = wait(clock + 100);
      statuses['grokbot-idle'] = { ...wait(clock + 200), idleOnline: true, cdpUp: true, label: '在线' };
      await push();
      assert.equal(await shown(), false, 'Only listed actionable waits can notify');
      assert.equal(await page.$eval('#turn-badge', el => el.hidden), true, 'The badge excludes invisible and idle entries');
    });
    await run('aggregated notice clears stale filters and reveals returned groups', async () => {
      await start(browser, origin, 'replying', ['c:/returned-a', 'c:/returned-b']);
      await page.type('#search', 'Working'); await tap('.session-item[data-session-id="' + working + '"]');
      statuses[first] = wait(clock + 100); statuses[second] = wait(clock + 200); await push();
      assert.equal(await page.$eval('#turn-notice-title', el => el.textContent), '2 个会话回来了');
      await tap('#turn-notice'); await page.waitForSelector('#list-screen:not([hidden])');
      assert.equal(await chip(), 'waitingUser');
      assert.equal(await page.$eval('#search', el => el.value), '');
      assert.deepEqual((await rows()).sort(), [first, second].sort());
    });
    await run('a notice from another client returns to that client’s waiting list', async () => {
      await start(browser, origin, 'replying', ['c:/cursor']);
      statuses['cursor-returned'] = wait(clock + 100); await push();
      await tap('#turn-notice'); await page.waitForSelector('#chat-screen:not([hidden])');
      await tap('#back-btn'); await page.waitForSelector('#list-screen:not([hidden])');
      assert.equal(await page.$eval('#engine-filter .on', el => el.dataset.engine), 'cursor');
      assert.equal(await chip(), 'waitingUser');
      assert.ok((await rows()).includes('cursor-returned'));
    });
    assert.deepEqual(errors, [], 'No page errors');
    assert.deepEqual(writes, [], 'No client controls or prompt submissions');
    console.log(JSON.stringify({ ok: results.every(r => r.ok), results, pageErrors: errors.length, clientWrites: writes.length }, null, 2));
    assert.ok(results.every(r => r.ok), 'Phone turn-notice regressions');
  } finally {
    await browser.close(); for (const entry of streams) entry.res.end();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
