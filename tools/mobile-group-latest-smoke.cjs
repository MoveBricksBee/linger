// Phone regression: expanding a project must reveal its newest rows, even from a bottom-pinned list.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const os = require('node:os');
const runtime = require('./decision-test-runtime.cjs');

const root = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const shared = path.resolve(__dirname, '../frontend/assets');
const out = path.join(os.tmpdir(), 'linger-mobile-group-latest-shots');
fs.mkdirSync(out, { recursive: true });
const keys = ['c:/fixture/lead', 'c:/fixture/short', 'c:/fixture/tail'];
const sessions = keys.flatMap((workspace, group) => Array.from({ length: group === 1 ? 1 : 30 }, (_, i) => ({
  id: ['lead', 'short', 'tail'][group] + '-' + i,
  platform: 'cursor', workspace, pinned: false,
  title: (i === 0 ? 'Newest ' : 'Older ') + workspace + ' ' + i,
  lastTs: Date.now() - group * 100000 - i * 1000,
  lastPreview: 'Project navigation fixture', messageCount: 1, lastRole: 'assistant',
})));
const frame = () => ({ sessions, bridgeConnected: true,
  waitSnapshot: { queueLength: 0, sessionQueueCounts: {}, sessionFronts: {}, sessionRuntimeStatuses: Object.fromEntries(sessions.map(s => [s.id, { status: Number(s.id.split('-').at(-1)) % 2 ? 'replying' : 'waitingUser' }])) },
  composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: Date.now() });
const streams = new Set();
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const server = http.createServer((req, res) => {
  const route = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  if (route === '/api/state') return json(frame());
  if (route === '/api/connection') return json({ ok: true, userId: 'latest-fixture', workspaceId: 'group-latest', generation: 1, capabilities: ['workspace-guard-v1'] });
  if (route.startsWith('/api/')) return json({ ok: true, commands: [], models: [], steps: [], order: [] });
  const asset = route.startsWith('/format-assets/')
    ? path.join(shared, path.basename(route))
    : route === '/artifacts.js' || route === '/artifacts.css'
      ? path.join(shared, 'linger-' + route.slice(1))
      : path.join(root, route === '/' ? 'index.html' : route.slice(1));
  if ((!asset.startsWith(root + path.sep) && !asset.startsWith(shared + path.sep)) || !fs.existsSync(asset)) {
    res.statusCode = 404; return res.end();
  }
  res.setHeader('content-type', asset.endsWith('.js') ? 'text/javascript' : asset.endsWith('.css') ? 'text/css' : 'text/html');
  res.end(fs.readFileSync(asset));
});

(async () => {
  let browser;
  const results = [], errors = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(),
      headless: true, windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
    for (const [width, height, reduced] of [[390, 844, false], [320, 640, true]]) {
      const page = await browser.newPage();
      page.setDefaultTimeout(7000);
      page.on('pageerror', e => errors.push(e.message));
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: reduced ? 'reduce' : 'no-preference' }]);
      await page.evaluateOnNewDocument(keys => {
        const scope = JSON.stringify([location.origin, 'latest-fixture', 'group-latest']);
        for (const prefix of ['', 'linger.partition.' + scope + '.']) {
          localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'cursor');
          localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
          localStorage.setItem(prefix + 'linger.mobile.groupCollapsed.v1', JSON.stringify(keys));
        }
        window.__frames = 0;
        const Native = window.EventSource;
        window.EventSource = class extends Native {
          constructor(...args) { super(...args); this.addEventListener('state', () => window.__frames++); }
        };
      }, keys);
      const head = key => '.group-head[data-group-key="' + key + '"]';
      const tap = async selector => {
        await page.waitForFunction(() => !document.getAnimations().some(a => a.playState === 'running' && a.effect?.getTiming().iterations !== Infinity));
        await page.$eval(selector, el => el.scrollIntoView({ block: 'nearest', behavior: 'instant' }));
        const point = await page.waitForFunction(selector => {
          const el = document.querySelector(selector); if (!el) return false;
          const r = el.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
          const hit = document.elementFromPoint(x, y);
          return hit && (hit === el || el.contains(hit)) ? { x, y } : false;
        }, {}, selector);
        const box = await point.jsonValue(); await point.dispose();
        await page.touchscreen.tap(box.x, box.y);
      };
      const tapGroupsToggle = async label => {
        await tap('#list-tools-trigger');
        const action = await page.$eval('#list-tools[open] #groups-toggle', el => ({
          label: el.textContent.trim(), height: el.offsetHeight, rect: el.getBoundingClientRect().toJSON(), viewport: innerWidth,
        }));
        assert.equal(action.label, label);
        assert.ok(action.height >= 44 && action.rect.left >= 0 && action.rect.right <= action.viewport,
          'Menu action fits with a full touch target: ' + JSON.stringify(action));
        await tap('#groups-toggle');
        assert.equal(await page.$eval('#list-tools', el => el.open), false);
        assert.equal(await page.evaluate(() => document.activeElement.id), 'list-tools-trigger');
      };
      const visibleNewest = async id => page.waitForFunction(id => {
        const list = document.getElementById('session-list'), row = list.querySelector('.swipe-wrap[data-session-id="' + id + '"]');
        if (!row) return false;
        let head = row.previousElementSibling;
        while (head && !head.classList.contains('group-head')) head = head.previousElementSibling;
        const box = list.getBoundingClientRect(), r = row.getBoundingClientRect();
        return r.top >= box.top + head.getBoundingClientRect().height - 1 && r.bottom <= box.bottom + 1;
      }, {}, id).catch(async error => {
        console.error('Newest row not visible', id, JSON.stringify(await page.$eval('#session-list', (list, id) => ({
          scrollTop: list.scrollTop, height: list.clientHeight, scrollHeight: list.scrollHeight,
          rect: list.getBoundingClientRect().toJSON(),
          heads: [...list.querySelectorAll('.group-head')].map(el => ({ key: el.dataset.groupKey, collapsed: el.classList.contains('collapsed'), rect: el.getBoundingClientRect().toJSON() })),
          rows: [...list.querySelectorAll('.swipe-wrap')].slice(0, 2).map(el => ({ id: el.dataset.sessionId, rect: el.getBoundingClientRect().toJSON() })),
          target: list.querySelector('.swipe-wrap[data-session-id="' + id + '"]')?.getBoundingClientRect().toJSON(),
        }), id), null, 2), errors);
        await page.screenshot({ path: path.join(out, width + '-failure.png') });
        throw error;
      });
      const scrollBottom = () => page.$eval('#session-list', el => { el.scrollTop = el.scrollHeight; });
      await page.goto('http://127.0.0.1:' + server.address().port + '/#k=mock', { waitUntil: 'networkidle2' });
      await page.waitForSelector(head(keys[0]));
      assert.equal(await page.$$('.session-item').then(rows => rows.length), 0);
      assert.ok(await page.evaluate(() => {
        const gap = document.getElementById('session-list').getBoundingClientRect().top
          - document.getElementById('status-filter').getBoundingClientRect().bottom;
        return gap >= 0 && gap <= 4;
      }), 'The list starts directly below the status filter');

      // All collapsed heads fit on one screen: the old near-bottom rule jumped to lead-29.
      await tap(head(keys[0]));
      await visibleNewest('lead-0');
      assert.equal(await page.$eval('#session-list', el => el.scrollTop), 0);
      assert.equal(await page.$eval('#chat-screen', el => el.hidden), true, 'Expansion stays in the project list');
      await page.screenshot({ path: path.join(out, width + '-first-project.png') });

      // The last long project starts at the bottom of an already scrollable list.
      await scrollBottom();
      await tap(head(keys[2]));
      await visibleNewest('tail-0');
      const tailIds = await page.$$eval('.group-head[data-group-key="c:/fixture/tail"] ~ .swipe-wrap', rows => rows.map(r => r.dataset.sessionId));
      assert.equal(tailIds[0], 'tail-0', 'Newest timestamp sorts first');
      assert.equal(tailIds.at(-1), 'tail-29', 'Oldest timestamp remains last');
      await page.screenshot({ path: path.join(out, width + '-last-project.png') });
      const before = await page.evaluate(() => window.__frames);
      push(); await page.waitForFunction(n => window.__frames > n, {}, before);
      await visibleNewest('tail-0');

      // Live refresh still preserves deliberate bottom scrolling.
      await scrollBottom();
      const beforeRefresh = await page.evaluate(() => window.__frames);
      push(); await page.waitForFunction(n => window.__frames > n, {}, beforeRefresh);
      assert.ok(await page.$eval('#session-list', el => el.scrollHeight - el.scrollTop - el.clientHeight < 2));
      const beforeCollapse = await page.$eval('#session-list', el => el.scrollTop);
      await tap(head(keys[2]));
      assert.ok(await page.$eval('#session-list', el => el.scrollTop) <= beforeCollapse, 'Collapse does not scroll forward');

      // Short projects still reveal their only row at the bottom edge.
      await tap(head(keys[1]));
      await visibleNewest('short-0');
      await tap(head(keys[1]));
      await tap(head(keys[0]));
      await tapGroupsToggle('全部展开分组');
      await visibleNewest('lead-0');
      assert.equal(await page.$$('.group-head.collapsed').then(rows => rows.length), 0, 'Expand all also keeps newest rows visible');
      // Navigation from a deliberately scrolled, fully expanded list must reveal
      // the newest matching row, including when its project is later in the list.
      sessions.find(s => s.id === 'tail-0').lastTs = Date.now() + 100000;
      const promotionFrame = await page.evaluate(() => window.__frames);
      push(); await page.waitForFunction(n => window.__frames > n, {}, promotionFrame);
      const filter = async status => {
        await scrollBottom();
        await page.$eval('#status-filter [data-status="' + status + '"]', el => el.click());
      };
      await filter('waitingUser'); await visibleNewest('tail-0');
      await filter('replying'); await visibleNewest('lead-1');
      await filter('all'); await visibleNewest('tail-0');
      // Expansion must settle before locating a later project's newest row.
      await tapGroupsToggle('全部折叠分组');
      await page.waitForFunction(() => !document.querySelectorAll('.swipe-wrap').length);
      await tapGroupsToggle('全部展开分组');
      await page.waitForFunction(() => !document.querySelector('#session-list').getAnimations({subtree:true}).some(a => a.id.startsWith('linger-group-')));
      await visibleNewest('tail-0');
      // Snapshot updates preserve the reader's deliberate scroll position.
      await scrollBottom();
      const countBeforeRefresh = await page.evaluate(() => window.__frames);
      push(); await page.waitForFunction(n => window.__frames > n, {}, countBeforeRefresh);
      assert.ok(await page.$eval('#session-list', el => el.scrollHeight - el.scrollTop - el.clientHeight < 2));
      // A collapsed list keeps its collapse choices across navigation.
      await page.$eval(head(keys[2]), el => el.click());
      await filter('waitingUser');
      assert.ok(await page.$eval(head(keys[2]), el => el.classList.contains('collapsed')));

      // The same menu remains available during batch selection.
      await tap('#list-tools-trigger');
      await tap('#select-btn');
      await tap('#select-all');
      const countSelected = () => page.$eval('#select-count', el => el.textContent);
      const selected = await countSelected();
      assert.match(selected, /^已选 [1-9]\d*$/);
      await page.focus('#list-tools-trigger');
      await page.keyboard.press('Enter');
      assert.deepEqual(await page.$$eval('#list-tools[open] button', buttons => buttons
        .filter(button => !button.closest('[hidden]')).map(button => button.id)), ['groups-toggle']);
      await page.keyboard.press('Tab');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'groups-toggle');
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => document.activeElement.id), 'list-tools-trigger');
      await page.waitForFunction(() => !document.querySelector('.session-item'));
      await tapGroupsToggle('全部展开分组');
      assert.equal(await countSelected(), selected, 'Folding groups preserves batch selection');
      await page.type('#search', 'Missing project');
      assert.equal(await page.$eval('#list-tools', el => el.hidden), true, 'Flat search hides the unavailable group action');

      // Restore the newest fixture before the next viewport run.
      sessions.find(s => s.id === 'tail-0').lastTs = sessions.find(s => s.id === 'tail-1').lastTs + 1000;
      results.push({ width, reducedMotion: reduced, passed: true });
      await page.close();
    }
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ results, screenshots: out, errors }, null, 2));
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
