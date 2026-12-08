// Reproduce the mixed silent/desktop phone list without connecting to real clients.
// node tools/mobile-status-layout-smoke.cjs [screenshot-directory]
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();

const web = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const assets = path.resolve(__dirname, '../frontend/assets');
const out = process.argv[2] && path.resolve(process.argv[2]);
if (out) fs.mkdirSync(out, { recursive: true });
const project = 'C:/fixture/current-project';
let sessions = [
  { id: 'chatgpt-desktop-wait', platform: 'chatgpt', title: 'Waiting desktop', workspace: project, chatgptTransport: 'desktop' },
  { id: 'chatgpt-silent-reply', platform: 'chatgpt', title: 'Replying silently', workspace: project, chatgptTransport: 'silent' },
  { id: 'chatgpt-desktop-offline', platform: 'chatgpt', title: 'Offline desktop', workspace: project },
  { id: 'cursor-other', platform: 'cursor', title: 'Other client', workspace: 'C:/fixture/other-client-project' },
].map((s, i) => ({ ...s, workspaceSource: 'authoritative', lastTs: 100 - i, messages: [] }));
const since = Date.now() - 1000;
let statuses = {
  'chatgpt-desktop-wait': { status: 'waitingUser', since },
  'chatgpt-silent-reply': { status: 'replying' },
  'cursor-other': { status: 'replying', since },
};
let portUp = false;
let stopError = false;
let view = null;
const streams = new Set(), stops = [], unexpectedWrites = [];
const frame = () => ({
  sessions, viewSessionId: view, activeSession: sessions.find(s => s.id === view) || null,
  bridgeConnected: true, chatgptPortUp: portUp,
  accountQuota: { chatgpt: { primary: { usedPercent: 28, windowDurationMins: 300 } } },
  stoppableSessionIds: Object.keys(statuses),
  waitSnapshot: { sessionRuntimeStatuses: statuses, sessionQueueCounts: {}, sessionFronts: {}, pendingWaits: [] },
  busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: Date.now(),
});
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const shared = new Map();
const serverSource = fs.readFileSync(path.join(web, '../mod.rs'), 'utf8');
for (const m of serverSource.matchAll(/"(\/format-assets\/[^"?#]+\.(?:js|css))"\s*=>/g)) shared.set(m[1], path.join(assets, path.basename(m[1])));
for (const name of ['workflows', 'dev-teams', 'artifacts', 'autonomous']) {
  for (const ext of ['js', 'css']) shared.set('/' + name + '.' + ext, path.join(assets, 'linger-' + name + '.' + ext));
}
shared.set('/icon.png', path.join(assets, 'linger-icon.png'));
const server = http.createServer(async (req, res) => {
  const route = new URL(req.url, 'http://fixture').pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  let raw = ''; for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (route === '/api/connection') return json({ok:true,protocolVersion:1,workspaceId:'fixture-workspace',userId:null,generation:1,capabilities:['account-switch-v1','workspace-guard-v1']});
  if (route === '/api/state') return json(frame());
  if (route === '/api/view') {
    if ('sessionId' in body) view = body.sessionId || null;
    json({ ok: true, frame: frame() }); return push();
  }
  if (route === '/api/stop') {
    stops.push(body.sessionIds);
    if (stopError) return json({ok: false, error: 'fixture stop failure'});
    for (const id of body.sessionIds) delete statuses[id];
    json({ ok: true, stopped: body.sessionIds, failed: [] }); return push();
  }
  if (route === '/api/mirror/archive' && body.kind === 'native') {
    return json({ steps: [], cursor: 1, totalSteps: 0, sourceGeneration: 'status-fixture', reset: !body.since });
  }
  if (route === '/api/mirror/archive' && body.kind === 'body') return json({ body: { kind: 'none' } });
  if (route.startsWith('/api/')) {
    const draftPresence = route === '/api/busy-auto' && typeof body.draftSessionId === 'string'
      && typeof body.draft === 'boolean' && Number.isFinite(body.draftSeq);
    if (req.method !== 'GET' && !draftPresence
      && !['/api/mirror/subscribe', '/api/mirror/unsubscribe', '/api/push/mute'].includes(route)) unexpectedWrites.push(route);
    return json({ ok: true, commands: [], models: [], steps: [], order: [], projects: [], sessions: [] });
  }
  const file = shared.get(route) || path.resolve(web, route === '/' ? 'index.html' : '.' + route);
  if ((!file.startsWith(web + path.sep) && !file.startsWith(assets + path.sep)) || !fs.existsSync(file)) {
    res.statusCode = 404; return res.end();
  }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : 'application/octet-stream');
  res.end(fs.readFileSync(file));
});

(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: runtime.browserPath(), windowsHide: true, headless: true,
      args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(8000); page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(() => {
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.statusFilter.v1', 'all');
      localStorage.setItem('linger.mobile.dnd.v1', '1');
    });
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'networkidle2' });
    await page.waitForSelector('.group-add').catch(async error=>{
      console.error(JSON.stringify({errors,body:(await page.$eval('body',node=>node.innerText)).slice(0,1600)}));
      throw error;
    });
    const tap = async selector => {
      const point = await page.$eval(selector, el => {
        const r = el.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
        const hit = document.elementFromPoint(x, y);
        return { x, y, reachable: r.width > 0 && r.height > 0 && (hit === el || el.contains(hit)) };
      });
      assert.ok(point.reachable, selector + ' is touch reachable');
      await page.touchscreen.tap(point.x, point.y);
      await page.waitForFunction(() => !document.querySelector('.status-list-ghost'));
    };
    const text = selector => page.$eval(selector, el => el.textContent);
    const hidden = selector => page.$eval(selector, el => el.hidden);
    const settled = selector => page.$eval(selector, el => Promise.allSettled(el.getAnimations().map(animation => animation.finished)));
    const selectClient = async engine => {
      await tap('#engine-more');
      await tap('#engine-more-menu [data-engine="' + engine + '"]');
      // Client selection can resume its remembered/unread conversation.
      if (await page.$eval('#chat-screen', node => !node.hidden)) await tap('#back-btn');
      await page.waitForFunction(() => !document.getElementById('list-screen').hidden);
    };
    await selectClient('chatgpt');
    await page.waitForFunction(()=>document.querySelector('#list-stop-all')?.dataset.engine === 'chatgpt' && document.querySelector('#stop-all-count')?.textContent === '2');
    assert.equal(await hidden('#bridge-help'), true, 'A closed optional CDP port does not warn on a healthy phone connection');
    push();
    assert.equal(await hidden('#bridge-chip'), true, 'Mixed desktop/silent lists stay normal across frames');
    assert.equal(await page.$eval('#conn-inline', el => el.classList.contains('show')), false, 'Established SSE has no reconnect warning');
    assert.equal(await page.$('#list-screen > #list-stop-all'), null, 'No permanent stop footer takes list space');
    assert.equal(await page.$('#list-busy-detail, .list-running'), null, 'Duplicate status summary was removed');
    assert.equal(await page.$eval('#list-tools', el => el.open), false, 'Stop remains in the closed tools menu');
    assert.equal(await text('#stop-all-count'), '2');
    assert.match(await text('#stop-all-description'), /ChatGPT.*2.*包含等待回复/);
    assert.equal(await page.$eval('body', el => el.innerText.includes('可停止')), false, 'No persistent stop statistics');
    // A new reply after returning from the remembered session exercises unread + quota together.
    statuses['chatgpt-desktop-wait'].since = since + 1;
    push();
    await page.waitForFunction(() => document.getElementById('turn-badge').textContent === '全部未读 1');

    for (const theme of ['dark', 'light']) {
      await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
      for (const width of [320, 390, 430]) {
        await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
        const sizes = await page.evaluate(() => {
          const rect = s => document.querySelector(s).getBoundingClientRect().toJSON();
          return { header: rect('#list-topbar'), brand: rect('#list-topbar .brand'), tools: rect('#list-topbar .topbar-right'),
            clientName: rect('.engine-current-name'), unread: rect('#turn-badge'),
            add: rect('.group-add'), full: document.documentElement.scrollWidth, quota: document.getElementById('quota-bar').hidden };
        });
        assert.ok(sizes.add.width >= 44 && sizes.add.height >= 44, 'Project add has a 44px touch target');
        assert.ok(sizes.full <= width && sizes.brand.right <= sizes.tools.left + 1, 'Header stays in one row ' + width + ' ' + theme);
        assert.ok(sizes.header.height <= 72, 'Compact header ' + width + ' ' + theme);
        assert.equal(sizes.quota, false, 'Quota ring remains in the compact header');
        assert.ok(sizes.clientName.width >= 40, 'Current client stays readable with unread + quota: ' + JSON.stringify(sizes));
        assert.ok(sizes.unread.width >= 44 && sizes.unread.height >= 44, 'Unread remains touch reachable beside quota');
        if (out) await page.screenshot({ path: path.join(out, width + '-' + theme + '.png') });
        await tap('#list-tools-trigger');
        await settled('.list-tools-menu');
        const menu = await page.evaluate(() => {
          const rect = s => document.querySelector(s).getBoundingClientRect().toJSON();
          return { menu: rect('.list-tools-menu'), stop: rect('#stop-all-btn'),
            nested: !!document.querySelector('#list-tools .list-tools-menu #stop-all-btn') };
        });
        assert.ok(menu.nested && menu.menu.left >= 0 && menu.menu.right <= width && menu.menu.bottom <= 844, 'Stop menu fits ' + width + ' ' + theme);
        assert.ok(menu.stop.height >= 44 && menu.stop.width >= 44, 'Stop keeps a touch target');
        if (out) await page.screenshot({ path: path.join(out, width + '-' + theme + '-menu.png') });
        await page.keyboard.press('Escape');
        assert.equal(await page.$eval('#list-tools', el => el.open), false);
        assert.equal(await page.evaluate(() => document.activeElement.id), 'list-tools-trigger');
      }
    }
    await page.setViewport({ width: 844, height: 390, isMobile: true, hasTouch: true });
    await tap('#list-tools-trigger');
    await settled('.list-tools-menu');
    await page.$eval('#stop-all-btn', el => el.scrollIntoView({block: 'nearest'}));
    assert.ok(await page.$eval('#stop-all-btn', el => {
      const r = el.getBoundingClientRect(), hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
      return r.bottom <= innerHeight && (hit === el || el.contains(hit));
    }), 'Scrollable tools menu keeps stop reachable in landscape');
    await page.keyboard.press('Escape');
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    for (const [button, panel] of [['#theme-btn', '#theme-sheet'], ['#alerts-btn', '#alerts-sheet']]) {
      await tap('#list-tools-trigger'); await tap('#mobile-account-entry');
      await page.waitForSelector('#mobile-account-panel[open]');
      await settled('#mobile-account-panel');
      await tap(button);
      await page.waitForFunction(s => !document.querySelector(s).hidden, {}, panel);
      assert.equal(await page.$eval('#list-tools', el => el.open), false);
      await tap('#account-menu-back'); await page.waitForFunction(s => document.querySelector(s).hidden, {}, panel);
      assert.equal(await page.evaluate(() => '#' + document.activeElement.id), button);
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.activeElement.id === 'mobile-account-entry');
    }

    const replyItem = '#session-list .session-item[data-session-id="chatgpt-silent-reply"]';
    const replyFlag = replyItem + ' .busy-flag';
    const waitFlag = '#session-list .session-item[data-session-id="chatgpt-desktop-wait"] .wait-flag';
    await tap('[data-status="replying"]');
    await page.waitForSelector(replyFlag + ' .status-dot.replying', { visible: true });
    assert.equal(await text(replyFlag), '', 'A just-started reply keeps its green dot without repeating the filter');
    assert.match(await page.$eval(replyItem, el => el.getAttribute('aria-label')), /回复中/);
    const replyStatus = statuses['chatgpt-silent-reply'];
    replyStatus.since = Date.now() - 180000;
    push();
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent === '3 分钟', {}, replyFlag);
    replyStatus.label = '正在整理结果';
    push();
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent === '正在整理结果 · 3 分钟', {}, replyFlag);
    delete replyStatus.label;

    await tap('[data-status="waitingUser"]');
    assert.equal(await hidden(waitFlag), true, 'An ordinary wait does not repeat the filter');
    const waitStatus = statuses['chatgpt-desktop-wait'];
    waitStatus.label = '需要决策';
    waitStatus.interactionKind = 'decision';
    push();
    await page.waitForSelector(waitFlag, { visible: true });
    assert.equal(await text(waitFlag), '需要决策');
    delete waitStatus.label;
    delete waitStatus.interactionKind;
    push();
    await tap('[data-status="all"]');
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent === '等待回复', {}, waitFlag);
    await page.waitForSelector(waitFlag, { visible: true });
    assert.match(await text(replyFlag), /^回复中 · \d+ 分钟$/);

    await tap('[data-status="offline"]');
    assert.deepEqual(await page.$$eval('#session-list .group-count', els => els.map(el => el.textContent)), ['1'], 'Offline filter excludes empty project shells');
    assert.equal(await text('#stop-all-count'), '2', 'Stop scope remains the selected client across filters');
    await tap('[data-status="all"]');
    assert.ok((await page.$$eval('#session-list .group-count', els => els.map(el => el.textContent))).includes('0'), 'All still offers other known projects');
    const add = await page.$eval('.group-add', el => { const r = el.getBoundingClientRect(); return { x: r.x + 2, y: r.y + r.height / 2 }; });
    await page.touchscreen.tap(add.x, add.y);
    await page.waitForFunction(() => !document.getElementById('compose-sheet').hidden);
    assert.equal(await page.$eval('.group-head', el => el.classList.contains('collapsed')), false, 'Outer edge of add does not toggle the group');
    await tap('#compose-close'); await page.waitForFunction(() => document.getElementById('compose-sheet').hidden);

    await tap('#list-tools-trigger');
    await page.focus('#stop-all-btn'); await page.keyboard.press('Enter');
    assert.equal(stops.length, 0, 'Keyboard stop needs confirmation');
    assert.equal(await text('#stop-all-label'), '确认停止 2 个？');
    await page.keyboard.press('Escape');
    await tap('#list-tools-trigger');
    await page.waitForFunction(() => !document.getElementById('stop-all-btn').classList.contains('confirm'));
    assert.equal(await text('#stop-all-label'), '停止全部', 'Closing the menu disarms confirmation');
    await page.focus('#stop-all-btn'); await page.keyboard.press('Enter');
    const silentStatus = statuses['chatgpt-silent-reply'];
    delete statuses['chatgpt-silent-reply'];
    push();
    await page.waitForFunction(() => document.getElementById('list-stop-all').hidden
      && !document.getElementById('stop-all-btn').classList.contains('confirm'));
    assert.equal(stops.length, 0, 'Dropping to one stoppable session cancels the armed batch action');
    statuses['chatgpt-silent-reply'] = silentStatus;
    push();
    await page.waitForFunction(() => !document.getElementById('list-stop-all').hidden);
    await page.focus('#stop-all-btn'); await page.keyboard.press('Enter');
    await selectClient('cursor');
    assert.equal(await text('#stop-all-count'), '1');
    assert.equal(await hidden('#list-stop-all'), true, 'One stoppable session uses its existing row action');
    assert.equal(await page.$eval('[data-swipe-id="cursor-other"] .swipe-stop', button => button.disabled), false);
    assert.match(await text('#stop-all-description'), /Cursor.*1/);
    assert.equal(await page.$eval('#stop-all-btn', el => el.classList.contains('confirm')), false, 'Switching clients disarms the old stop confirmation');
    await selectClient('chatgpt');
    await tap('#list-tools-trigger');
    stopError = true;
    await page.focus('#stop-all-btn'); await page.keyboard.press('Enter'); await page.keyboard.press('Enter');
    await page.waitForFunction(() => !document.getElementById('stop-all-btn').disabled && !document.getElementById('stop-all-btn').classList.contains('confirm'));
    assert.equal(stops.length, 1);
    assert.equal(await page.$eval('#list-tools', el => el.open), true, 'Failure keeps the menu available for retry');
    assert.equal(await text('#stop-all-label'), '停止全部');
    stopError = false;
    await page.focus('#stop-all-btn'); await page.keyboard.press('Enter'); await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.getElementById('list-stop-all').hidden);
    assert.equal(await page.$eval('#list-tools', el => el.open), false, 'Successful stop closes tools');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'list-tools-trigger');
    assert.deepEqual(stops, Array.from({length: 2}, () => ['chatgpt-desktop-wait', 'chatgpt-silent-reply']), 'Failure and retry stop only the selected client, including user waits');
    assert.equal(statuses['cursor-other'].status, 'replying');
    sessions = sessions.filter(s => s.chatgptTransport === 'silent'); push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.equal(await hidden('#bridge-chip'), true, 'Silent-only lists do not warn about desktop CDP');
    sessions.push({ id: 'chatgpt-legacy', platform: 'chatgpt', title: 'Legacy desktop', workspace: project }); push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.equal(await hidden('#bridge-chip'), true, 'Legacy desktop sessions do not imply a failed phone connection either');
    portUp = true; push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.deepEqual(errors, []); assert.deepEqual(unexpectedWrites, []);
    console.log('PASS: clean list without stop footer, scoped stop inside tools, close/client-switch disarms, confirmation and focus, 320/390/430 light/dark and landscape reachability; connection, filters and settings preserved.');
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
