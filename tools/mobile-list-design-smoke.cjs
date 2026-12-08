// Shipped phone resources, realistic list data, and a private in-process API.
// --before captures the saved source snapshot; normal mode verifies the change.
// --capture-only photographs current resources without change-specific assertions.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
function loadPuppeteer() {
  const override = process.env.LINGER_PUPPETEER_MODULE || process.env.LINGER_PUPPETEER_PATH;
  if (override) return require(override);
  const candidates = ['puppeteer-core', 'puppeteer',
    ...new Set([process.env.TEMP, os.tmpdir(), '/tmp'].filter(Boolean))].map(candidate =>
    candidate.startsWith('puppeteer') ? candidate : path.join(candidate, 'linger-mobile-probe/node_modules/puppeteer-core'));
  for (const candidate of candidates) {
    let resolved;
    try { resolved = require.resolve(candidate); } catch (error) {
      if (error.code !== 'MODULE_NOT_FOUND') throw error;
      continue;
    }
    return require(resolved);
  }
  throw new Error('Puppeteer is unavailable. Set LINGER_PUPPETEER_MODULE to an installed puppeteer-core module.');
}
function browserExecutable() {
  const override = process.env.LINGER_BROWSER_EXECUTABLE || process.env.CHROME_PATH;
  if (override) return override;
  const candidates = process.platform === 'darwin' ? [
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
  ] : process.platform === 'win32' ? [
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
  ] : ['/usr/bin/google-chrome', '/usr/bin/google-chrome-stable', '/usr/bin/chromium', '/usr/bin/chromium-browser'];
  const executable = candidates.find(candidate => fs.existsSync(candidate));
  if (!executable) throw new Error('Browser is unavailable. Set LINGER_BROWSER_EXECUTABLE to Chrome or Edge.');
  return executable;
}
function assertTopbarSeparation({ topControls, brandIcon }, context) {
  const overlaps = (a, b) => Math.min(a.right, b.right) - Math.max(a.left, b.left) > .5
    && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > .5;
  for (let index = 0; index < topControls.length; index++) {
    const control = topControls[index];
    for (const other of topControls.slice(index + 1)) {
      assert.equal(overlaps(control, other), false,
        context + ': ' + control.selector + ' and ' + other.selector + ' have separate touch areas: '
          + JSON.stringify({ control, other }));
    }
    if (brandIcon) assert.equal(overlaps(control, brandIcon), false,
      context + ': ' + control.selector + ' does not overlap the brand icon');
  }
}
function classifyApiRequest(method, route, body = {}) {
  if (method === 'GET' || method === 'HEAD') return { kind: 'read', reason: 'HTTP read' };
  if (method !== 'POST') return { kind: 'write', reason: 'Unexpected API mutation method' };
  const hasOnly = keys => body && typeof body === 'object' && !Array.isArray(body)
    && Object.keys(body).every(key => keys.includes(key));
  // These POSTs only read history or track the current phone's local view.
  // All other routes/actions are writes, including newly added API endpoints.
  if (route === '/api/view' && hasOnly(['sessionId', 'hidden', 'includeFrame', 'includeMirror', 'composerId', 'preferRecent', 'historyFirst', 'knownHistoryRevision']))
    return { kind: 'presence', reason: 'Current view, visibility and optional history snapshot' };
  if (route === '/api/busy-auto' && hasOnly(['draftSessionId', 'draft', 'draftSeq'])
    && typeof body.draftSessionId === 'string' && typeof body.draft === 'boolean'
    && Number.isInteger(body.draftSeq)) return { kind: 'presence', reason: 'Draft-presence report only' };
  if (['/api/mirror/subscribe', '/api/mirror/unsubscribe'].includes(route)
    && hasOnly(['composerId']) && typeof body.composerId === 'string')
    return { kind: 'presence', reason: 'Current view mirror subscription only' };
  if (route === '/api/mirror/archive') return { kind: 'read', reason: 'Read archived execution history' };
  if (route === '/api/session-autonomy' && ['status', 'preflight', 'activity'].includes(body?.action))
    return { kind: 'read', reason: 'Session-autonomy query: ' + body.action };
  if (route === '/api/dev-teams' && body?.action === 'autonomous' && body.request?.action === 'getAutonomousGoals')
    return { kind: 'read', reason: 'Read current autonomous goals' };
  return { kind: 'write', reason: 'API route/action is not an allowed read or local-presence report' };
}
async function assertGroupSummaryLabels(page, context) {
  const summaries = await page.$$eval('.group-toggle .group-wait, .group-toggle .group-busy', elements =>
    elements.filter(el => !el.hidden && el.getBoundingClientRect().height > 0).map(el => ({
      kind: el.className, text: el.textContent.trim(), label: el.closest('.group-toggle').getAttribute('aria-label') || '',
    })));
  for (const summary of summaries) assert.ok(summary.text && summary.label.includes(summary.text),
    context + ': visible ' + summary.kind + ' summary is included in the disclosure label');
  return summaries;
}
const puppeteer = loadPuppeteer();
const before = process.argv.includes('--before');
const captureOnly = before || process.argv.includes('--capture-only');
const out = path.resolve(process.argv.find(arg => arg.startsWith('--out='))?.slice(6)
  || 'output/mobile-list-quality-20261117/' + (before ? 'before-chinese' : captureOnly ? 'baseline' : 'after'));
const web = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const assets = path.resolve(__dirname, '../frontend/assets');
const backup = path.resolve(__dirname, '../.tmp/session-list-polish-20261115');
const sourceSnapshotArg = process.argv.find(arg => arg.startsWith('--source-snapshot='))?.slice(18);
const sourceSnapshot = sourceSnapshotArg ? path.resolve(sourceSnapshotArg) : before ? backup : null;
fs.mkdirSync(out, { recursive: true });
// A failed rerun must not leave the previous revision's success report in place.
fs.rmSync(path.join(out, 'report.json'), { force: true });
const now = Date.now(), workspace = 'C:/lcc/workspace/empty/linger';
const sessions = [
  ['list', '列表底栏精简', '源码已改好：**停止全部**已收进列表菜单。'],
  ['followups', '推荐操作连续长按', '**推荐操作**支持连续长按，输入后保留已有草稿。'],
  ['scroll', '会话滚动修复', '进入会话直接定位最新内容，返回时保留列表位置。'],
  ['push', '提交并推送全部改动', '已全部提交并推送。'],
  ['supply', '云猫与1688货源筛选', '纳入普号、白号货源，继续筛选符合条件的商品。'],
  ['reply', '检查桌面连接状态', '正在核对连接状态与重试结果。'],
  ['offline', '项目文档整理', '说明与验证记录已归档。'],
].map(([id, title, lastPreview], index) => ({
  id, title, lastPreview, platform: 'chatgpt', workspace: id === 'supply'
    ? 'C:/lcc/workspace/one-click-delivery' : workspace,
  workspaceSource: 'authoritative', lastTs: now - index * 60000,
  chatgptTransport: 'silent', messageCount: 1,
  messages: [{ id: 'message-' + id, role: 'assistant', body: lastPreview, ts: now }],
}));
const statuses = Object.fromEntries(sessions.slice(0, 5).map(s => [s.id, { status: 'waitingUser', since: now - 60000 }]));
statuses.reply = { status: 'replying', since: now - 18000 };
const busyAuto = { sessions: {}, sent: {}, pending: [], draftSessionIds: [] };
const outboxCounts = {};
let view = null;
const streams = new Set(), writes = [], apiPosts = [], errors = [], measurements = [], checks = [];
const frame = () => ({
  sessions, viewSessionId: view, activeSession: sessions.find(s => s.id === view) || null,
  bridgeConnected: true, chatgptPortUp: false, ts: Date.now(),
  accountQuota: { chatgpt: { primary: { usedPercent: 61, windowDurationMins: 300 } } },
  stoppableSessionIds: Object.keys(statuses),
  waitSnapshot: { sessionRuntimeStatuses: statuses, pendingWaits: [], sessionQueueCounts: {}, sessionFronts: {} },
  busyAuto, outboxCounts,
});
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const shared = new Map();
const nativeServer = fs.readFileSync(path.resolve(web, '../mod.rs'), 'utf8');
for (const match of nativeServer.matchAll(/"(\/format-assets\/[^"?#]+\.(?:js|css|woff2))"\s*=>[^\n]*?include_bytes!\("([^"]+)"\)/g)) {
  shared.set(match[1], path.resolve(web, '..', match[2]));
}
for (const name of ['artifacts', 'workflows', 'dev-teams', 'autonomous', 'automation', 'session-autonomy', 'instructions', 'mirror-history']) {
  for (const ext of ['js', 'css']) shared.set('/' + name + '.' + ext, path.join(assets, 'linger-' + name + '.' + ext));
}
shared.set('/icon.png', path.join(assets, 'linger-icon.png'));
const server = http.createServer(async (req, res) => {
  const route = new URL(req.url, 'http://fixture').pathname;
  const json = data => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(data)); };
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  let raw = ''; for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (route.startsWith('/api/') && !['GET', 'HEAD'].includes(req.method)) {
    const record = { method: req.method, route, body, ...classifyApiRequest(req.method, route, body) };
    apiPosts.push(record);
    if (record.kind === 'write') writes.push(record);
  }
  if (route === '/api/connection') return json({ ok: true, protocolVersion: 1, workspaceId: 'list-design-fixture', userId: null,
    generation: 1, capabilities: ['account-switch-v1', 'workspace-guard-v1'] });
  if (route === '/api/state') return json(frame());
  if (route === '/api/view') {
    if ('sessionId' in body) view = body.sessionId || null;
    json({ ok: true, frame: frame() }); return push();
  }
  if (route.startsWith('/api/')) {
    return json({ ok: true, commands: [], models: [], sessions: [], projects: [], steps: [], order: [] });
  }
  const snapshot = sourceSnapshot && ['/', '/app.js', '/app.css'].includes(route);
  const file = snapshot ? path.join(sourceSnapshot, route === '/' ? 'index.html' : path.basename(route))
    : shared.get(route) || path.resolve(web, route === '/' ? 'index.html' : '.' + route);
  if (![web, assets, sourceSnapshot].filter(Boolean).some(root => file.startsWith(root + path.sep)) || !fs.existsSync(file)) {
    res.statusCode = 404; return res.end();
  }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css'
    : file.endsWith('.html') ? 'text/html' : file.endsWith('.woff2') ? 'font/woff2' : 'application/octet-stream');
  res.end(fs.readFileSync(file));
});

(async () => {
  let browser, page;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: browserExecutable(),
      windowsHide: true, headless: true, args: ['--no-first-run'] });
    page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
    await page.evaluateOnNewDocument(() => {
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.statusFilter.v1', 'all');
      localStorage.setItem('linger.mobile.theme.v1', 'light');
    });
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'networkidle2' });
    await page.waitForSelector('.session-item');
    const choose = async status => {
      await page.$eval('#status-filter [data-status="' + status + '"]', el => el.click());
      await page.waitForFunction(status => document.querySelector('#status-filter .on')?.dataset.status === status
        && !document.querySelector('.status-list-ghost'), {}, status);
    };
    if (!captureOnly) {
      const list = '#session-list';
      await page.waitForSelector(list + ' > .group-head + .swipe-wrap');
      const firstView = await page.$eval(list, el => {
        const head = el.querySelector('.group-head').getBoundingClientRect();
        const row = el.querySelector('.session-item').getBoundingClientRect();
        return { top: el.scrollTop, scrollable: el.scrollHeight > el.clientHeight,
          firstVisible: row.top >= head.bottom && row.bottom <= el.getBoundingClientRect().bottom };
      });
      assert.deepEqual(firstView, { top: 0, scrollable: true, firstVisible: true },
        'The latest conversation is fully visible on the initial short-screen frame');
      await page.$eval(list, el => { el.scrollTop = el.scrollHeight; });
      const extra = { ...sessions.at(-1), id: 'extra-offline', lastTs: now - 600000, messages: [] };
      sessions.push(extra);
      push();
      await page.waitForSelector('[data-session-id="extra-offline"]');
      assert.ok(await page.$eval(list, el => el.scrollHeight - el.scrollTop - el.clientHeight < 2),
        'A user who scrolled to the bottom stays there on update');
      sessions.pop();
      push();
      await page.waitForSelector('[data-session-id="extra-offline"]', { hidden: true });
      await page.$eval(list, el => { el.scrollTop = 0; });
      checks.push('Initial short-screen list reveals the latest row and live updates preserve a user-scrolled bottom');

      for (const route of ['/api/compose', '/api/cursor/group-session', '/api/grok-bot/delete-group', '/api/new-mutation']) {
        assert.equal(classifyApiRequest('POST', route).kind, 'write', route + ' cannot escape the write audit');
      }
      assert.equal(classifyApiRequest('POST', '/api/view', { sessionId: 'list', includeFrame: true, preferRecent: true }).kind, 'presence');
      assert.equal(classifyApiRequest('POST', '/api/busy-auto', { draftSessionId: 'list', draft: false, draftSeq: 1 }).kind, 'presence');
      assert.equal(classifyApiRequest('POST', '/api/busy-auto', {
        draftSessionId: 'list', draft: false, draftSeq: 1, enabled: true,
      }).kind, 'write', 'Draft-presence exemption cannot conceal an automation change');
      assert.equal(classifyApiRequest('POST', '/api/session-autonomy', { action: 'status' }).kind, 'read');
      assert.equal(classifyApiRequest('POST', '/api/session-autonomy', { action: 'control' }).kind, 'write');
      checks.push('Default-deny API write audit with explicit read and local-presence exemptions');
      const tick = String.fromCharCode(96);
      const examples = [
        ['源码已改好：**停止全部**已收进菜单。', '源码已改好：停止全部已收进菜单。'],
        ['# 标题\n\n- **第一项**\n- [说明](https://example.com)', '标题 第一项 说明'],
        [tick + 'src/**/*.ts' + tick + ' 与 ' + tick + 'a*b' + tick, 'src/**/*.ts 与 a*b'],
        ['\\*字面星号\\*', '*字面星号*'],
        ['![截图](https://example.com/image.png)', '截图'],
        ['<img src=x onerror=window.previewExecuted=1>', '<img src=x onerror=window.previewExecuted=1>'],
      ];
      for (const [source, expected] of examples) {
        assert.equal(await page.evaluate(source => lingerMobilePreviewText(source), source), expected);
      }
      assert.equal(await page.evaluate(() => window.previewExecuted), undefined);
      checks.push('Markdown preview text, links, images, escaped stars, literal code and HTML safety');
    }
    for (const theme of ['light', 'dark']) {
      await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
      for (const width of [320, 390, 430]) {
        await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
        for (const status of ['all', 'waitingUser']) {
          await choose(status);
          // Unread appearance has its own short animation; photograph its resting state.
          await page.waitForFunction(() => !document.getAnimations().some(animation =>
            animation.playState === 'running' && animation.effect?.target?.classList.contains('unread-dot')));
          const data = await page.evaluate(() => {
            const rect = el => el.getBoundingClientRect().toJSON();
            const visible = el => !!el && !el.hidden && el.getBoundingClientRect().height > 0;
            const rows = [...document.querySelectorAll('#session-list .session-item')];
            const rgb = value => value.match(/[\d.]+/g).map(Number);
            const background = el => {
              if (!el) return [255, 255, 255];
              const color = rgb(getComputedStyle(el).backgroundColor);
              const alpha = color[3] ?? 1;
              const parent = alpha < 1 ? background(el.parentElement) : color;
              return color.slice(0, 3).map((channel, index) => channel * alpha + parent[index] * (1 - alpha));
            };
            const luminance = value => value.slice(0, 3).map(channel => channel / 255)
              .map(channel => channel <= .04045 ? channel / 12.92 : Math.pow((channel + .055) / 1.055, 2.4))
              .reduce((sum, channel, i) => sum + channel * [.2126, .7152, .0722][i], 0);
            const ratio = (a, b) => (Math.max(luminance(a), luminance(b)) + .05)
              / (Math.min(luminance(a), luminance(b)) + .05);
            const contrast = [
              '.session-title', '.session-preview .txt', '.session-time', '.group-name',
              '.wait-flag', '.busy-flag', '.quota-summary-label', '.quota-summary-value',
            ].map(selector => [selector, document.querySelector(selector)])
              .filter(([, el]) => visible(el))
              .map(([selector, el]) => ({ selector, ratio: ratio(rgb(getComputedStyle(el).color), background(el)) }));
            const search = document.getElementById('search');
            contrast.push({ selector: 'search placeholder', ratio: ratio(rgb(getComputedStyle(search, '::placeholder').color),
              background(search)) });
            const text = [...document.querySelectorAll('.session-preview .txt, .session-time, #turn-badge, .quota-summary-label, .quota-summary-value')]
              .filter(visible).map(el => ({ selector: el.className || el.id,
                fontSize: parseFloat(getComputedStyle(el).fontSize), box: rect(el),
                clippedVertically: el.scrollHeight > el.clientHeight + 1 }));
            const topbar = document.getElementById('list-topbar');
            const topControls = [...topbar.querySelectorAll('button')].filter(visible).map(el => ({
              selector: el.id || el.className, ...rect(el),
            }));
            const brand = topbar.querySelector('.brand-icon');
            const clientName = topbar.querySelector('.engine-current-name');
            const filters = document.getElementById('status-filter');
            return {
              width: innerWidth, overflow: document.documentElement.scrollWidth > innerWidth,
              clientNameFits: clientName.scrollWidth <= clientName.clientWidth + 1,
              statusChipsFit: filters.scrollWidth <= filters.clientWidth + 1,
              contrast, text, topControls, brandIcon: visible(brand) ? rect(brand) : null,
              rows: rows.map(el => ({
                id: el.dataset.sessionId, item: rect(el), title: rect(el.querySelector('.session-title')),
                hasAvatar: !!el.querySelector('.session-avatar, .client-icon'),
                unreadDot: el.querySelector('.unread-dot') ? rect(el.querySelector('.unread-dot')) : null,
                time: rect(el.querySelector('.session-time')), bg: getComputedStyle(el).backgroundColor,
                image: getComputedStyle(el).backgroundImage,
                preview: rect(el.querySelector('.session-preview')), previewText: rect(el.querySelector('.txt')),
                titleBadges: el.querySelectorAll('.session-row .wait-flag').length,
                visibleWait: visible(el.querySelector('.wait-flag')),
              })),
              groupWaits: [...document.querySelectorAll('.group-wait')].filter(visible).length,
              controls: ['.list-search', '#list-tools-trigger', '#status-filter .on', '.group-add'].map(selector => ({
                selector, ...rect(document.querySelector(selector)),
              })),
              canvas: getComputedStyle(document.getElementById('list-screen')).backgroundColor,
              separateTools: !document.querySelector('.list-search #list-tools'),
            };
          });
          if (!captureOnly) data.groupSummaryLabels = await assertGroupSummaryLabels(page, theme + ' ' + width + ' ' + status);
          measurements.push({ theme, width, status, ...data });
          if (!captureOnly) {
            assert.equal(data.overflow, false, theme + ' ' + width + ' has no horizontal page overflow');
            assert.equal(data.clientNameFits, true, 'ChatGPT is fully readable beside unread and quota');
            assert.equal(data.statusChipsFit, true, 'All five status choices fit at normal text size');
            assert.equal(data.separateTools, true, 'List tools sit outside the search field');
            for (const sample of data.contrast) assert.ok(sample.ratio >= 4.5, theme + ' ' + sample.selector + ' text contrast: ' + sample.ratio);
            assert.equal(data.rows.length, status === 'all' ? 7 : 5);
            for (const row of data.rows) {
              assert.equal(row.hasAvatar, false, 'The client identity does not repeat in the session row');
              assert.ok(row.title.left === row.preview.left && row.title.left - row.item.left <= 32,
                'Title and preview share the leading text column');
              if (row.unreadDot) assert.ok(row.item.left <= row.unreadDot.left && row.unreadDot.right < row.title.left,
                'The unread marker sits inside the row gutter');
              assert.equal(row.titleBadges, 0, 'Runtime badges cannot consume title space');
              assert.equal(row.image, 'none', 'Rows never receive a wait background overlay');
              assert.equal(row.bg, data.canvas, 'Wait rows share the normal canvas');
              assert.ok(row.title.right <= row.time.left && row.time.right <= width - 15, 'Title and time fit');
              assert.ok(row.preview.top >= row.title.bottom && row.preview.bottom <= row.item.bottom,
                'Preview remains below the title and inside its row');
              assert.ok(row.previewText.width >= 32 && row.previewText.right <= row.item.right - 15,
                'Status labels leave readable preview space inside the row');
              assert.ok(row.item.height >= 44, 'Rows remain touch reachable');
              if (status === 'waitingUser') assert.equal(row.visibleWait, false, 'Selected wait filter removes repeated labels');
            }
            if (status === 'waitingUser') assert.equal(data.groupWaits, 0, 'Project summaries do not repeat selected wait counts');
            for (const control of data.controls) assert.ok(control.height >= 44, control.selector + ' keeps a 44px touch target');
            for (const sample of data.text) {
              assert.ok(sample.fontSize >= (sample.selector === 'txt' ? 14 : 12), sample.selector + ' remains readable');
              assert.equal(sample.clippedVertically, false, sample.selector + ' is not clipped vertically');
            }
            for (const control of data.topControls) {
              assert.ok(control.width >= 44 && control.height >= 44, control.selector + ' has a 44px touch area');
              assert.ok(control.left >= 0 && control.right <= width + 1, control.selector + ' fits in the viewport');
            }
            assertTopbarSeparation(data, theme + ' ' + width + ' ' + status);
          }
          await page.screenshot({ path: path.join(out, theme + '-' + width + '-' + status + '.png') });
        }
      }
    }
    if (!captureOnly) {
      await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
      await page.evaluate(() => lingerMobileApplyTheme('light'));
      await choose('all');
      assert.equal(await page.$eval('[data-session-id=list] .txt', el => el.textContent), '源码已改好：停止全部已收进列表菜单。');
      const firstGroupSize = await page.$eval('.group-head .group-count', el => Number(el.textContent));
      assert.equal(await page.$eval('.group-toggle', el => el.tagName), 'BUTTON', 'Group collapse is a native button');
      assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'true');
      // Acquire focus on the current node while mock state updates replace rows.
      const focusFirstGroup = () => page.waitForFunction(() => {
        const button = document.querySelector('#session-list .group-toggle');
        button?.focus({ preventScroll: true });
        return button && document.activeElement === button;
      });
      await focusFirstGroup();
      await page.keyboard.press('Enter');
      await page.waitForFunction(expected => document.querySelectorAll('#session-list .session-item').length === expected,
        {}, sessions.length - firstGroupSize);
      assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'false',
        'Enter collapses the group exactly once');
      await focusFirstGroup();
      await page.keyboard.press('Space');
      await page.waitForFunction(expected => document.querySelectorAll('#session-list .session-item').length === expected,
        {}, sessions.length);
      assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'true',
        'Space expands the group exactly once');
      await focusFirstGroup();
      const focusedGroup = await page.evaluate(() => {
        window.groupFocusedBefore = document.activeElement;
        return document.activeElement.closest('.group-head').dataset.groupKey;
      });
      sessions[1].lastPreview += '（分组焦点核对）';
      push();
      await page.waitForFunction(() => !window.groupFocusedBefore.isConnected);
      assert.deepEqual(await page.evaluate(() => ({
        isToggle: document.activeElement.classList.contains('group-toggle'),
        key: document.activeElement.closest('.group-head')?.dataset.groupKey,
      })), { isToggle: true, key: focusedGroup }, 'SSE restores the same group button focus');
      await page.keyboard.press('ArrowLeft');
      await page.waitForFunction(() => document.activeElement.classList.contains('group-del')
        && document.activeElement.closest('.group-head').classList.contains('open'));
      assert.equal(await page.evaluate(() => document.activeElement.closest('.group-head').dataset.groupKey), focusedGroup,
        'ArrowLeft focuses the same group deletion action');
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => document.activeElement.classList.contains('group-toggle')
        && !document.activeElement.closest('.group-head').classList.contains('open'));
      assert.deepEqual(await page.evaluate(() => ({
        key: document.activeElement.closest('.group-head').dataset.groupKey,
        expanded: document.activeElement.getAttribute('aria-expanded'),
      })), { key: focusedGroup, expanded: 'true' }, 'Escape returns focus without collapsing the group');
      checks.push('Native group button, Enter/Space activation, SSE focus and ArrowLeft/Escape recovery');
      const swipeStart = await page.$eval('.group-toggle .group-name', el => {
        const box = el.getBoundingClientRect();
        const x = Math.min(box.right - 2, innerWidth - 48), y = box.top + box.height / 2;
        return { x, y, width: innerWidth, onName: document.elementFromPoint(x, y) === el };
      });
      assert.ok(swipeStart.onName && swipeStart.x >= 72 && swipeStart.width - swipeStart.x > 44,
        'Group swipe starts on the name inside its button, away from the status-paging edge');
      const touch = await page.target().createCDPSession();
      let touchActive = false;
      try {
        await touch.send('Input.dispatchTouchEvent', {
          type: 'touchStart', touchPoints: [{ x: swipeStart.x, y: swipeStart.y }],
        });
        touchActive = true;
        for (const distance of [18, 36, 54, 72]) {
          await touch.send('Input.dispatchTouchEvent', {
            type: 'touchMove', touchPoints: [{ x: swipeStart.x - distance, y: swipeStart.y }],
          });
        }
        await touch.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        touchActive = false;
        await page.waitForFunction(() => {
          const group = document.querySelector('.group-head.open');
          return group && !group.classList.contains('settling')
            && getComputedStyle(group.querySelector('.group-del')).visibility === 'visible';
        });
        assert.equal(await page.$eval('.group-head.open', el => el.dataset.groupKey), focusedGroup);
        assert.equal(await page.$eval('.group-head.open .group-toggle', el => el.getAttribute('aria-expanded')), 'true',
          'A 72px native swipe reveals deletion without collapsing the group');
        await page.screenshot({ path: path.join(out, 'light-390-group-swipe.png') });
        await page.focus('.group-head.open .group-del');
        await page.keyboard.press('Escape');
        await page.waitForFunction(() => !document.querySelector('.group-head.open'));
        assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'true',
          'Cancelling the revealed deletion leaves the group expanded');
      } finally {
        if (touchActive) await touch.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] }).catch(() => {});
        await touch.detach();
      }
      checks.push('Native touch swipe from inside the group button reveals deletion and cancels without a write');
      await page.focus('.session-item[data-session-id=list]');
      await page.evaluate(() => { window.listFocusedBefore = document.activeElement; });
      sessions[0].lastPreview += '（已核对）';
      sessions[0].lastTs = Date.now();
      push();
      await page.waitForFunction(() => !window.listFocusedBefore.isConnected);
      assert.equal(await page.evaluate(() => document.activeElement.dataset.sessionId), 'list', 'SSE preserves keyboard focus');
      const openedView = page.waitForResponse(response => {
        const request = response.request();
        return new URL(response.url()).pathname === '/api/view' && request.method() === 'POST'
          && JSON.parse(request.postData() || '{}').sessionId === 'list';
      });
      await page.keyboard.press('Enter');
      await page.waitForFunction(() => !document.getElementById('chat-screen').hidden);
      assert.equal((await openedView).status(), 200, 'Keyboard entry loads the selected conversation');
      assert.equal(view, 'list', 'Enter opens the focused conversation');
      await page.$eval('#back-btn', el => el.click());
      await page.waitForFunction(() => !document.getElementById('list-screen').hidden);
      checks.push('Keyboard entry and focus retention across SSE replacement');

      await page.$eval('#search', el => { el.value = '不存在的会话'; el.dispatchEvent(new Event('input', { bubbles: true })); });
      await page.waitForFunction(() => !document.getElementById('list-empty').hidden);
      await page.$eval('#empty-clear', el => el.click());
      await page.waitForSelector('#session-list .session-item');
      await choose('replying');
      assert.equal(await page.$eval('.group-busy', el => el.hidden), true, 'Reply filter removes repeated project summary');
      await choose('all');
      await page.$eval('#list-tools-trigger', el => el.click());
      await page.$eval('#select-btn', el => el.click());
      await page.waitForFunction(() => document.getElementById('list-screen').classList.contains('is-selecting'));
      await page.focus('.session-item[data-session-id=list]');
      await page.keyboard.press('Space');
      assert.equal(await page.$eval('.session-item[data-session-id=list]', el => el.getAttribute('aria-pressed')), 'true');
      assert.equal(await page.$eval('#select-count', el => el.textContent), '已选 1');
      const selectGutter = await page.$eval('.session-item.is-unread[aria-pressed]', row => {
        const box = selector => row.querySelector(selector).getBoundingClientRect();
        return { checkEnd: box('.session-check').right, dotStart: box('.unread-dot').left,
          dotEnd: box('.unread-dot').right, titleStart: box('.session-title').left };
      });
      assert.ok(selectGutter.checkEnd < selectGutter.dotStart && selectGutter.dotEnd < selectGutter.titleStart,
        'Multiselect keeps the checkbox, unread mark and title separated');
      await page.screenshot({ path: path.join(out, 'light-390-selection.png') });
      const groupPick = await page.$eval('.group-check', el => {
        const box = el.getBoundingClientRect();
        const edgeTarget = document.elementFromPoint(box.left + 3, box.top + box.height / 2);
        return { width: box.width, height: box.height, x: box.left + 3, y: box.top + box.height / 2,
          edgeReachable: el === edgeTarget || el.contains(edgeTarget) };
      });
      assert.ok(groupPick.width >= 44 && groupPick.height >= 44, 'Group selection has a 44px touch area');
      assert.equal(groupPick.edgeReachable, true, 'The outer selection touch area is not covered');
      await page.focus('.group-check');
      await page.keyboard.press('Enter');
      assert.equal(await page.$eval('.group-check', el => el.getAttribute('aria-pressed')), 'true');
      assert.equal(await page.$eval('#select-count', el => el.textContent), '已选 ' + firstGroupSize);
      assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'true',
        'Group selection does not collapse the group');
      await page.mouse.click(groupPick.x, groupPick.y);
      assert.equal(await page.$eval('#select-count', el => el.textContent), '已选 0', 'Group selection responds at its touch-area edge');
      assert.equal(await page.$eval('.group-toggle', el => el.getAttribute('aria-expanded')), 'true');
      await page.$eval('#select-cancel', el => el.click());
      checks.push('Empty search recovery, reply filter, keyboard selection and group touch-area edge');

      const filterMotion = await page.$eval('#status-filter [data-status="waitingUser"]', chip => {
        const initialX = el => {
          const transform = el?.getAnimations().find(animation =>
            animation.effect.getKeyframes()[0]?.transform?.startsWith('translateX('))
            ?.effect.getKeyframes()[0].transform;
          return transform ? Number.parseFloat(transform.slice('translateX('.length)) : 0;
        };
        const list = document.getElementById('session-list');
        chip.click();
        const forward = initialX(list);
        chip.click();
        return { forward, back: initialX(list), ghosts: document.querySelectorAll('.status-list-ghost').length };
      });
      assert.ok(filterMotion.forward > 0 && filterMotion.back < 0, 'Status clicks slide in both directions');
      assert.equal(filterMotion.ghosts, 1, 'Rapid status clicks replace the previous outgoing list');
      await page.waitForFunction(() => !document.querySelector('.status-list-ghost'));
      checks.push('Status clicks slide in both directions and clean up after rapid reversal');

      sessions[0].title = '完整保留很长的中文会话名称以及API状态排查与连接恢复验证';
      push();
      await page.waitForFunction(() => document.querySelector('[data-session-id=list] .session-title')?.textContent.includes('完整保留'));
      const longTitle = await page.$eval('.session-item[data-session-id=list]', el => {
        const title = el.querySelector('.session-title'), time = el.querySelector('.session-time');
        return { clipped: title.scrollWidth > title.clientWidth, fits: title.getBoundingClientRect().right <= time.getBoundingClientRect().left,
          label: el.getAttribute('aria-label') };
      });
      assert.ok(longTitle.clipped && longTitle.fits && longTitle.label.includes(sessions[0].title));
      await page.screenshot({ path: path.join(out, 'light-390-long-title.png') });
      // Web text zoom is a layout stress fixture, not a physical iOS/Android
      // Dynamic Type check. Rem-based text must actually grow before we test fit.
      for (const theme of ['light', 'dark']) {
        await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
        await page.setViewport({ width: 320, height: 844, isMobile: true, hasTouch: true });
        await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
        const zoom = await page.evaluate(() => {
          const rect = el => el.getBoundingClientRect().toJSON();
          const visible = el => !!el && !el.hidden && el.getBoundingClientRect().height > 0;
          const topbar = document.getElementById('list-topbar');
          const brand = topbar.querySelector('.brand-icon');
          return { overflow: document.documentElement.scrollWidth > innerWidth,
            topControls: [...topbar.querySelectorAll('button')].filter(visible)
              .map(el => ({ selector: el.id || el.className, ...rect(el) })),
            brandIcon: visible(brand) ? rect(brand) : null,
            titleSize: parseFloat(getComputedStyle(document.querySelector('.session-title')).fontSize),
            previewSize: parseFloat(getComputedStyle(document.querySelector('.session-preview')).fontSize),
            rows: [...document.querySelectorAll('#session-list .session-item')].map(el => ({
              item: rect(el), title: rect(el.querySelector('.session-title')), time: rect(el.querySelector('.session-time')),
              preview: rect(el.querySelector('.session-preview')), text: rect(el.querySelector('.txt')),
            })),
            controls: [...document.querySelectorAll('#list-topbar button, .group-toggle, .group-add')].filter(visible)
              .map(el => ({ selector: el.id || el.className, ...rect(el) })),
          };
        });
        zoom.groupSummaryLabels = await assertGroupSummaryLabels(page, theme + ' 320 200% text');
        measurements.push({ theme, width: 320, textZoom: '200%', ...zoom });
        assert.equal(zoom.overflow, false, theme + ' 200% text has no page overflow');
        assert.ok(zoom.titleSize >= 32 && zoom.previewSize >= 28, '200% zoom enlarges the actual list text');
        for (const row of zoom.rows) {
          assert.ok(row.title.width >= 32 && row.title.right <= row.time.left && row.time.right <= 305,
            'Enlarged title leaves visible text and readable time');
          assert.ok(row.preview.top >= row.title.bottom && row.preview.bottom <= row.item.bottom,
            'Enlarged preview stays below the title and inside its row');
          assert.ok(row.text.width >= 28 && row.text.right <= 305, 'Enlarged status labels leave preview space');
        }
        for (const control of zoom.controls) assert.ok(control.left >= 0 && control.right <= 321 && control.height >= 44,
          control.selector + ' remains reachable with 200% text');
        assertTopbarSeparation(zoom, theme + ' 320 200% text');
        await page.screenshot({ path: path.join(out, theme + '-320-text-200.png') });
        await page.waitForSelector('#status-filter[data-overflow-end]:not([data-overflow-start])');
        await page.focus('#status-filter .on');
        await page.keyboard.press('End');
        await page.waitForSelector('#status-filter[data-overflow-start]:not([data-overflow-end]) [data-status="offline"].on');
        await page.evaluate(() => { document.documentElement.style.removeProperty('font-size'); });
        await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
        await page.waitForSelector('#status-filter:not([data-overflow-start], [data-overflow-end]) [data-status="offline"].on');
        await page.setViewport({ width: 320, height: 844, isMobile: true, hasTouch: true });
        await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
        await page.waitForSelector('#status-filter[data-overflow-start]:not([data-overflow-end]) [data-status="offline"].on');
        await page.keyboard.press('Home');
        await page.waitForSelector('#status-filter[data-overflow-end]:not([data-overflow-start]) [data-status="all"].on');
        await page.waitForFunction(() => !document.querySelector('.status-list-ghost'));
        await page.evaluate(() => { document.documentElement.style.removeProperty('font-size'); });
      }
      checks.push('320px light/dark layout, keyboard paging and selected filter visibility after resize and 200% text zoom');
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      const reducedMotion = await page.$eval('#status-filter [data-status="waitingUser"]', chip => {
        chip.click();
        return { selected: chip.getAttribute('aria-checked'), ghost: !!document.querySelector('.status-list-ghost') };
      });
      assert.deepEqual(reducedMotion, { selected: 'true', ghost: false });
      checks.push('Long title truncates without hiding time; full accessible title; reduced-motion switching');

      await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
      await choose('all');
      const dialogGroup = await page.$eval('.group-head', el => el.dataset.groupKey);
      for (const cancel of ['button', 'Escape']) {
        await page.focus('.group-toggle');
        await page.keyboard.press('ArrowLeft');
        await page.keyboard.press('Enter');
        await page.waitForSelector('#group-delete-dialog[open]');
        await page.evaluate(() => { window.dialogGroupBefore = document.querySelector('.group-toggle'); });
        sessions[0].lastPreview += '（弹框期间更新）';
        push();
        await page.waitForFunction(() => !window.dialogGroupBefore.isConnected);
        if (cancel === 'button') await page.$eval('#group-delete-cancel', el => el.click());
        else await page.keyboard.press('Escape');
        await page.waitForFunction(key => !document.getElementById('group-delete-dialog').open
          && document.activeElement.matches('.group-toggle')
          && document.activeElement.closest('.group-head').dataset.groupKey === key, {}, dialogGroup);
      }
      checks.push('Delete-dialog cancellation and native Escape restore the current group button after SSE');

      // Exercise real rendered counters and combined runtime facts, rather than
      // changing text nodes to manufacture a layout-only state.
      for (const id of Object.keys(statuses)) delete statuses[id];
      sessions.splice(0, sessions.length, ...Array.from({ length: 200 }, (_, index) => ({
        id: 'pressure-' + index, platform: 'chatgpt', title: '压力会话 ' + index,
        workspace: 'C:/fixture/大型项目的中文名称与工作区', workspaceSource: 'authoritative',
        lastTs: now - index * 1000, messageCount: 1, lastPreview: '状态更新与大字列表检查', chatgptTransport: 'silent',
      })), { id: 'pressure-reply', platform: 'chatgpt', title: '执行中的会话', workspace: 'C:/fixture/reply-project',
        workspaceSource: 'authoritative', lastTs: now - 300000, lastPreview: '运行状态摘要检查', chatgptTransport: 'silent' });
      sessions.push({ ...sessions[0], id: 'pressure-other-client', platform: 'claude' });
      for (const session of sessions) statuses[session.id] = {
        status: session.id === 'pressure-reply' ? 'replying' : 'waitingUser', since: now - 60000,
      };
      busyAuto.sessions['pressure-0'] = { enabled: true, maxCount: 10 };
      busyAuto.sent['pressure-0'] = { used: 3 };
      busyAuto.pending.push({ sessionId: 'pressure-0' });
      outboxCounts['pressure-0'] = 12;
      push();
      await page.waitForFunction(() => document.querySelector('.group-count')?.textContent === '200');
      await page.waitForSelector('#engine-more .engine-unread-dot');
      await page.setViewport({ width: 320, height: 844, isMobile: true, hasTouch: true });
      for (const theme of ['light', 'dark']) {
        await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
        for (const zoom of [100, 200]) {
          await page.evaluate(zoom => { document.documentElement.style.fontSize = zoom + '%'; }, zoom);
          for (const selection of [false, true]) {
            if (selection) {
              await page.$eval('#list-tools-trigger', el => el.click());
              await page.$eval('#select-btn', el => el.click());
            }
            await page.$eval('#session-list', el => { el.scrollTop = 0; });
            const pressure = await page.evaluate(() => {
              const rect = el => el.getBoundingClientRect().toJSON();
              const group = document.querySelector('.group-toggle');
              const row = document.querySelector('[data-session-id="pressure-0"] .session-item');
              const preview = row.querySelector('.session-preview');
              const name = document.querySelector('.engine-current-name');
              return { group: rect(group), name: rect(group.querySelector('.group-name')),
                badgeText: document.getElementById('turn-badge').textContent,
                compactHeader: Math.abs(rect(document.getElementById('engine-more')).top - rect(document.getElementById('turn-badge')).top) < 1,
                clientNameFits: name.scrollWidth <= name.clientWidth,
                nameFont: parseFloat(getComputedStyle(group.querySelector('.group-name')).fontSize),
                groupParts: [...group.querySelectorAll('.group-name,.group-count,.group-wait')].map(rect),
                row: rect(row), preview: rect(preview), text: rect(preview.querySelector('.txt')), viewportHeight: innerHeight,
                topControls: [...document.querySelectorAll('#list-topbar button,#select-bar button')]
                  .filter(el => el.getBoundingClientRect().height > 0).map(el => ({ selector: el.id || el.className, ...rect(el) })),
                facts: [...preview.querySelectorAll('.wait-flag,.busy-count,.queue-flag')].map(el => ({
                  text: el.textContent, font: parseFloat(getComputedStyle(el).fontSize), ...rect(el),
                })) };
            });
            measurements.push({ theme, width: 320, pressureCount: 200, textZoom: zoom + '%', selection, ...pressure });
            assertTopbarSeparation(pressure, 'Large counters and combined runtime facts');
            if (zoom === 100 && !selection) {
              assert.equal(pressure.badgeText, '全部未读 99+');
              assert.equal(pressure.compactHeader && pressure.clientNameFits, true,
                'ChatGPT, quota and cross-client unread share one row with a capped badge');
            }
            assert.ok(pressure.row.top >= 0 && pressure.row.bottom <= pressure.viewportHeight,
              'The complete combined-status fixture row is visible for inspection');
            assert.ok(pressure.name.width >= pressure.nameFont * 2,
              'Large counters leave at least two readable project-name characters');
            for (const part of pressure.groupParts) assert.ok(part.left >= pressure.group.left - 1
              && part.right <= pressure.group.right + 1 && part.bottom <= pressure.group.bottom + 1,
              'Project identity and status stay inside the disclosure button');
            assert.equal(pressure.facts.length, 3, 'Waiting, automation and queue facts are all rendered');
            assert.match(pressure.facts[1].text, /自动回复.*会代回.*代回 3\/10/);
            for (const fact of pressure.facts) {
              assert.ok(fact.font >= 12 * zoom / 100, 'All list metadata follows text zoom');
              assert.ok(fact.left >= pressure.preview.left - 1 && fact.right <= pressure.preview.right + 1
                && fact.bottom <= pressure.row.bottom, 'Runtime facts remain visible within the row');
            }
            assert.ok(pressure.text.width >= 28 && pressure.text.right <= pressure.row.right - 15
              && pressure.text.bottom <= pressure.row.bottom, 'Combined runtime facts leave readable preview content');
            const summaries = await assertGroupSummaryLabels(page, '200-session runtime facts');
            assert.ok(summaries.some(summary => summary.kind === 'group-busy'), 'Replying group summary is covered');
            await page.screenshot({ path: path.join(out, theme + '-320-pressure-' + zoom + (selection ? '-selection' : '') + '.png') });
            if (selection) await page.$eval('#select-cancel', el => el.click());
          }
        }
      }
      await page.evaluate(() => { document.documentElement.style.removeProperty('font-size'); });
      checks.push('200-session project counters and combined automation/queue facts at 100/200% text in both themes and selection modes');
      assert.deepEqual(writes, [], 'Design checks never stop, send, create or delete conversations');
    }
    assert.deepEqual(errors, [], 'No browser runtime errors');
    fs.writeFileSync(path.join(out, 'report.json'), JSON.stringify({ before, captureOnly, sourceSnapshot, checks, measurements, errors, writes, apiPosts }, null, 2));
    console.log('PASS: ' + (captureOnly ? 'source baseline captured' : checks.join('; ')));
  } catch (error) {
    fs.writeFileSync(path.join(out, 'failure.json'), JSON.stringify({ error: error.stack, checks, errors, writes }, null, 2));
    if (page && !page.isClosed()) await page.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
    console.error(JSON.stringify({ streams: streams.size, checks, errors, ui: page ? await page.evaluate(() => ({
      focus: document.activeElement?.outerHTML?.slice(0, 250), oldConnected: window.listFocusedBefore?.isConnected,
      preview: document.querySelector('[data-session-id=list] .txt')?.textContent,
      conn: document.getElementById('conn-inline')?.textContent, listHidden: document.getElementById('list-screen')?.hidden,
    })).catch(() => null) : null }));
    throw error;
  } finally {
    try {
      if (browser) await browser.close();
    } finally {
      for (const res of streams) res.end();
      server.closeAllConnections();
      await new Promise(resolve => server.close(resolve));
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
