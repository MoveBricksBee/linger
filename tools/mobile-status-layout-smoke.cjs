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
let portUp = false, bridgeUp = true, chatQuotaError = '';
let stopError = false;
let view = null;
const streams = new Set(), stops = [], unexpectedWrites = [];
const chatRepairs = [], retries = [];
let chatPolls = 0, chatBusy = true;
const offlineId = 'chatgpt-desktop-offline';
const antigravity = {}, repairs = [], repairReads = [];
let antigravityQuota = null;
const quotaJobs = new Map(), quotaPosts = [], quotaReads = [];
let quotaResults = [], loseQuotaResponse = false;
let environment, repairError = false;
const frame = () => ({
  sessions, viewSessionId: view, activeSession: sessions.find(s => s.id === view) || null,
  bridgeConnected: bridgeUp, chatgptPortUp: portUp, ...antigravity,
  accountQuota: { chatgpt: { primary: { usedPercent: 28, windowDurationMins: 300 }, ...(chatQuotaError ? {error:chatQuotaError} : {}) },
    ...(antigravityQuota ? { antigravity: antigravityQuota } : {}) },
  stoppableSessionIds: Object.keys(statuses),
  waitSnapshot: { sessionRuntimeStatuses: statuses, sessionQueueCounts: {}, sessionFronts: {}, pendingWaits: [] },
  busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: Date.now(),
});
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const shared = new Map();
const serverSource = fs.readFileSync(path.join(web, '../mod.rs'), 'utf8');
for (const m of serverSource.matchAll(/"(\/format-assets\/[^"?#]+\.(?:js|css))"\s*=>/g)) shared.set(m[1], path.join(assets, path.basename(m[1])));
for (const name of ['workflows', 'dev-teams', 'artifacts', 'autonomous', 'session-autonomy']) {
  for (const ext of ['js', 'css']) shared.set('/' + name + '.' + ext, path.join(assets, 'linger-' + name + '.' + ext));
}
shared.set('/icon.png', path.join(assets, 'linger-icon.png'));
const server = http.createServer(async (req, res) => {
  const { pathname: route, searchParams } = new URL(req.url, 'http://fixture');
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  let raw = ''; for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (route === '/api/connection') return json({ok:true,protocolVersion:1,workspaceId:'fixture-workspace',userId:null,generation:1,capabilities:['account-switch-v1','workspace-guard-v1']});
  if (route === '/api/state') return json(frame());
  if (route === '/api/chatgpt/environment' && chatBusy) {
    return json({connected:false,canRepair:false,busy:true,message:'ChatGPT 正在处理任务，请完成后再修复'});
  }
  if (route === '/api/chatgpt/environment') return json({ connected:false, canRepair:true, restartRequired:true, repairId:'chat' });
  if (route === '/api/chatgpt/repair') {
    if (req.method === 'POST') {
      chatRepairs.push(body);
      res.statusCode = 504;
      return json({ error:'desktop_timeout' });
    }
    assert.equal(searchParams.get('repairId'), 'chat');
    chatPolls++;
    return json({ connected:true });
  }
  if (route === '/api/session-autonomy' && body.action === 'retry_desktop_connection') {
    retries.push(body);
    return json({ queued:true });
  }
  if (route === '/api/session-autonomy' && body.action === 'status') {
    const goal = { id:'repair-goal', mode:'unattended', phase:retries.length ? 'running' : 'reconciling',
      control_revision:3, requirement:'核对原任务', requirement_revision:1, rounds_used:0 };
    return json({ available:true, accountScope:'fixture', schedules:[], goals:body.sessionId === offlineId ?
      [{ sessionId:offlineId, goal, revision:1 + retries.length, desktopConnectionPending:!retries.length,
        runtime:{ nextWakeAtMs:Date.now() + 300000 }, lastProgressPhase:'attaching' }] : [] });
  }
  if (route === '/api/antigravity/quota-refresh' && req.method === 'POST') {
    quotaPosts.push(body.requestId);
    assert.ok(!quotaJobs.has(body.requestId), 'quota repair must not re-submit');
    quotaJobs.set(body.requestId, quotaResults.shift());
    if (loseQuotaResponse) { loseQuotaResponse = false; res.statusCode = 504; return json({error:'desktop_timeout'}); }
    res.statusCode = 202; return json({pending:true});
  }
  if (route === '/api/antigravity/quota-refresh' && req.method === 'GET') {
    const id = searchParams.get('requestId');
    quotaReads.push(id);
    assert.ok(quotaJobs.has(id));
    antigravityQuota = quotaJobs.get(id);
    json({ok:true, antigravity:antigravityQuota}); return push();
  }
  if (route === '/api/antigravity/environment' && req.method === 'GET') return json(environment);
  if (route === '/api/antigravity/repair' && req.method === 'POST') {
    repairs.push(body);
    if (body.repairId === 'launch') {
      // The desktop received the command but the relay lost its response.
      res.statusCode = 504;
      return json({ ok: false, error: 'desktop_timeout' });
    }
    res.statusCode = 202;
    return json({ ok: true, pending: true });
  }
  if (route === '/api/antigravity/repair' && req.method === 'GET') {
    const repairId = searchParams.get('repairId');
    repairReads.push(repairId);
    if (repairReads.at(-2) !== repairId) return json({ ok: true, pending: true });
    if (repairError) {
      res.statusCode = 409;
      return json({ ok: false, error: 'Antigravity 主进程尚未退出' });
    }
    antigravity.antigravityPortUp = true;
    json({ ok: true, connected: true });
    return push();
  }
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

    await tap('[data-status="offline"]');
    await page.waitForSelector('#session-list [data-session-id="chatgpt-desktop-offline"]', {visible:true});
    await tap('#session-list .session-item[data-session-id="chatgpt-desktop-offline"]');
    await page.waitForSelector('.lsa-disclosure', {visible:true});
    await tap('.lsa-disclosure');
    const fix = '[data-control="repair_connection"]';
    await page.waitForSelector(fix, {visible:true});
    await settled('.lsa-detail');
    assert.match(await text('.lsa-state'), /等待 ChatGPT 连接/);
    assert.match(await text('.lsa-summary'), /自动重试/);
    if (out) await page.screenshot({ path: path.join(out, 'chatgpt-repair.png') });
    await tap(fix);
    await page.waitForFunction(() => document.querySelector('.lsa-action-status')?.textContent.includes('正在处理任务'));
    assert.equal(chatRepairs.length, 0);
    chatBusy = false;
    await tap(fix);
    await page.waitForSelector('#bridge-repair-dialog[open]');
    assert.match(await text('#bridge-repair-dialog'), /ChatGPT.*中断.*自动重试/s);
    if (out) await page.screenshot({ path: path.join(out, 'chatgpt-confirm.png') });
    push();
    await tap('#bridge-repair-cancel');
    await page.waitForSelector(fix + ':enabled');
    assert.equal(chatRepairs.length, 0);
    await tap(fix);
    await page.waitForSelector('#bridge-repair-dialog[open]');
    await tap('#bridge-repair-confirm');
    await page.waitForFunction(() => document.querySelector('.lsa-state')?.textContent === '执行中');
    assert.equal(await text('.lsa-action-status'), '');
    assert.equal(await page.$(fix), null);
    assert.deepEqual(chatRepairs, [{repairId:'chat', confirmRestart:true}]);
    assert.equal(chatPolls, 1);
    assert.deepEqual(retries, [{action:'retry_desktop_connection', sessionId:offlineId, goalId:'repair-goal', expectedRevision:3}]);
    await tap('#back-btn');
    await page.waitForFunction(() => !document.getElementById('list-screen').hidden);
    console.log('PASS ChatGPT task repair: cancel, confirm, lost POST, poll, retry original task');
    await tap('[data-status="all"]');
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
    // The earlier failed stop leaves a persistent notice over the connection row.
    if (await page.$('.linger-notice-close')) {
      await tap('.linger-notice-close');
      await page.waitForSelector('.linger-notice', { hidden: true });
    }
    assert.equal(statuses['cursor-other'].status, 'replying');
    sessions = sessions.filter(s => s.chatgptTransport === 'silent'); push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.equal(await hidden('#bridge-chip'), true, 'Silent-only lists do not warn about desktop CDP');
    sessions.push({ id: 'chatgpt-legacy', platform: 'chatgpt', title: 'Legacy desktop', workspace: project }); push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.equal(await hidden('#bridge-chip'), true, 'Legacy desktop sessions do not imply a failed phone connection either');
    portUp = true; push();
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);

    // Every supported-client diagnostic uses the same topbar trigger.
    const issueTrigger = '#environment-issues-trigger';
    const issuePanel = '#environment-issues-panel';
    const openIssues = async () => {
      await page.waitForSelector(issueTrigger,{visible:true});
      if (await hidden(issuePanel)) await tap(issueTrigger);
      await page.waitForSelector(issuePanel,{visible:true});
      assert.equal(await page.$eval(issueTrigger, el=>!!el.closest('#list-topbar .topbar-right')),true);
      assert.ok(await page.$eval(issuePanel, el=>{const r=el.getBoundingClientRect();return r.left>=0&&r.right<=innerWidth&&r.bottom<=innerHeight}));
    };
    bridgeUp = false; push();
    for (const mode of ['cursor','claude','grok','grok-bot','kiro']) {
      await selectClient(mode); await openIssues();
      assert.match(await text('#bridge-chip'), /MCP 未连接|CDP 未连接/);
      assert.equal(await hidden('#bridge-repair'),true,'no unsupported restart action for '+mode);
      assert.equal(await hidden('#antigravity-quota-repair'),true);
      await tap(issueTrigger);
    }
    await selectClient('chatgpt');
    assert.equal(await hidden('#environment-issues'), true, 'optional desktop CDP is not a ChatGPT phone fault');
    chatQuotaError = '模拟额度读取失败'; push();
    await openIssues();
    assert.match(await text('#environment-quota-detail'), /模拟额度读取失败/);
    assert.equal(await hidden('#antigravity-quota-repair'),true);
    chatQuotaError = ''; bridgeUp = true; push();
    await page.waitForFunction(()=>document.getElementById('environment-issues').hidden);

    // Legacy desktops still explain the problem. Only an explicit action on
    // a supported desktop may restart the selected Antigravity client.
    antigravity.antigravityPortUp = false;
    sessions.push({ id: 'antigravity-offline', platform: 'antigravity', title: '离线会话', workspace: project });
    push();
    await selectClient('antigravity');
    await openIssues();
    await page.waitForSelector('#bridge-chip', { visible: true });
    assert.equal(await text('#bridge-chip'), '调试端口未开');
    assert.equal(await hidden('#bridge-repair'), true);
    antigravity.antigravityRepairSupported = true; push();
    const ready = async () => { await openIssues(); await page.waitForSelector('#bridge-repair:enabled', { visible: true }); };
    const openRepair = async () => {
      await ready(); await tap('#bridge-repair');
      await page.waitForSelector('#bridge-repair-dialog[open]', { visible: true });
    };
    const expectFailure = async error => {
      await page.waitForSelector('#bridge-explanation', { visible: true });
      await page.waitForFunction(msg => document.getElementById('bridge-explanation').textContent.includes(msg), {}, error);
      await ready();
    };
    await ready();
    assert.match(await text('#bridge-repair'), /修复并重启/);
    await selectClient('chatgpt');
    assert.equal(await hidden('#bridge-repair'), true);
    await selectClient('antigravity');
    await page.evaluate(() => lingerMobileApplyTheme('dark'));
    environment = { connected: false, canRepair: true, restartRequired: true, repairId: 'cancel' };
    for (const width of [320, 428]) {
      await page.setViewport({ width, height: 926, isMobile: true, hasTouch: true });
      await page.waitForFunction(width => innerWidth === width, {}, width);
      await openIssues();
      if (!await page.$eval('#bridge-help', el => el.open)) await tap('#bridge-help summary');
      await page.waitForSelector('#bridge-explanation', { visible: true });
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      if (out) await page.screenshot({ path: path.join(out, width + '-repair.png') });
      await openRepair();
      assert.match(await text('#bridge-repair-dialog'), /Antigravity/);
      assert.match(await text('#bridge-repair-dialog'), /中断|丢失/);
      if (out) await page.screenshot({ path: path.join(out, width + '-repair-confirm.png') });
      await tap('#bridge-repair-cancel');
      await ready();
    }
    await openRepair();
    antigravity.antigravityPortUp = true; push();
    await page.waitForSelector('#bridge-repair-dialog[open]', { hidden: true });
    assert.equal(await hidden('#bridge-repair'), true, 'An external recovery disarms confirmation');
    antigravity.antigravityPortUp = false; push();
    await ready();
    environment = { connected: false, canRepair: false, busy: true, message: 'Antigravity 正在处理任务' };
    await tap('#bridge-repair');
    await expectFailure(environment.message);
    assert.deepEqual(repairs, [], 'Neither cancel nor a busy environment may trigger a launch');

    environment = { connected: false, canRepair: true, restartRequired: true, repairId: 'restart' };
    repairError = true;
    await openRepair(); await tap('#bridge-repair-confirm');
    await page.waitForSelector('#bridge-repair-dialog[open]', { hidden: true });
    await page.waitForSelector('#bridge-repair:disabled', { visible: true });
    await tap('#bridge-repair');
    push();
    await expectFailure('主进程尚未退出');
    assert.deepEqual(repairs, [{ repairId: 'restart', confirmRestart: true }], 'Double taps do not restart twice');
    repairError = false;
    environment = { ...environment, restartRequired: false, repairId: 'launch' };
    await openRepair(); await tap('#bridge-repair-confirm');
    await page.waitForFunction(() => document.getElementById('bridge-help').hidden);
    assert.equal(await hidden('#bridge-repair'), true);
    assert.deepEqual(repairs, [{ repairId: 'restart', confirmRestart: true }, { repairId: 'launch', confirmRestart: false }]);
    assert.deepEqual(repairReads, ['restart', 'restart', 'launch', 'launch'], 'Poll the original repair without resubmitting it');
    // Quota error can exist even when the CDP port is already open, so the
    // independent quota popover must offer a repair without a forced restart.
    antigravity.antigravityQuotaRepairSupported = true;
    antigravityQuota = {ok:false,error:'Antigravity 读取共享额度失败：未登录'};
    quotaResults = [antigravityQuota]; push();
    const quotaButton = '#antigravity-quota-repair';
    const openQuota = async () => {
      await openIssues();
      await page.waitForSelector(quotaButton + ':enabled', {visible:true});
    };
    await openQuota();
    assert.equal(await page.$eval(quotaButton, el => el.getBoundingClientRect().height >= 44), true);
    await tap(quotaButton);
    await page.waitForSelector(quotaButton + ':disabled', {visible:true});
    await page.waitForFunction(() => document.querySelector('#antigravity-quota-repair')?.textContent.includes('重试'));
    assert.match(await text(issuePanel), /额度修复未完成.*未登录/s);
    assert.equal(repairs.length, 2, 'a login error must not restart the client');
    if (await page.$('.linger-notice-close')) await tap('.linger-notice-close');
    quotaResults = [{ok:true,usedPercent:25,updatedAt:Date.now(),usageGroups:[]}];
    loseQuotaResponse = true;
    await openQuota(); await tap(quotaButton);
    await page.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '75%');
    assert.equal(quotaPosts.length, 2);
    assert.deepEqual(quotaReads, quotaPosts, 'lost response is recovered by reading the original refresh receipt');
    assert.equal(repairs.length, 2);
    if (await page.$('.linger-notice-close')) await tap('.linger-notice-close');
    const connectionFailure = {ok:false,error:'Antigravity 本机连接不可用'};
    antigravityQuota = connectionFailure;
    antigravity.antigravityPortUp = false;
    environment = {connected:false, canRepair:true, restartRequired:true, repairId:'quota-restart'};
    quotaResults = [connectionFailure]; push();
    await openQuota(); await tap(quotaButton);
    await page.waitForSelector('#bridge-repair-dialog[open]');
    assert.match(await text('#bridge-repair-dialog'), /连接恢复后重新读取额度，不会重发消息/);
    assert.equal(await page.$eval('#bridge-repair-dialog', el=>el.dataset.purpose), 'quota');
    await tap('#bridge-repair-cancel');
    await openQuota();
    assert.equal(repairs.length, 2, 'cancel does not restart from quota panel');
    quotaResults = [connectionFailure, {ok:true,usedPercent:10,updatedAt:Date.now(),usageGroups:[]}];
    await openQuota(); await tap(quotaButton);
    await page.waitForSelector('#bridge-repair-dialog[open]');
    await tap('#bridge-repair-confirm');
    await page.waitForFunction(() => document.querySelector('#quota-bar .quota-summary-value')?.textContent === '90%');
    assert.equal(repairs.length, 3);
    assert.deepEqual(repairs.at(-1),{repairId:'quota-restart',confirmRestart:true});
    assert.equal(quotaPosts.length, 5);
    assert.deepEqual(quotaReads, quotaPosts);
    assert.deepEqual(errors, []); assert.deepEqual(unexpectedWrites, []);
    console.log('PASS: scoped stop, confirmation and focus, 320/390/430 light/dark and landscape reachability; filters and settings preserved; 320/428 Antigravity repair, cancellation, busy, retry and recovery.');
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
