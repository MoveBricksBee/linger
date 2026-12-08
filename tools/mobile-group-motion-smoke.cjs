// Phone regression: expanding a project must reveal its newest rows, even from a bottom-pinned list.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

const root = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const shared = path.resolve(__dirname, '../frontend/assets');
const out = path.resolve(__dirname, '../.linger-recon/mobile-group-motion-20261102');
fs.mkdirSync(out, { recursive: true });
const keys = ['c:/fixture/hellome', 'c:/fixture/short', 'c:/fixture/tail'];
const sessions = keys.flatMap((workspace, group) => Array.from({ length: group === 0 ? 8 : group === 1 ? 1 : 30 }, (_, i) => ({
  id: ['lead', 'short', 'tail'][group] + '-' + i,
  platform: 'cursor', workspace, pinned: false,
  title: (i === 0 ? 'Newest ' : 'Older ') + workspace + ' ' + i,
  lastTs: Date.now() - group * 100000 - i * 1000,
  lastPreview: 'Project navigation fixture', messageCount: 1, lastRole: 'assistant',
})));
const frame = () => ({ sessions, bridgeConnected: true,
  waitSnapshot: { queueLength: 0, sessionQueueCounts: {}, sessionFronts: {}, sessionRuntimeStatuses: {} },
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
  if (route === '/api/connection') return json({ ok: true, userId: 'motion-fixture', workspaceId: 'group-motion', generation: 1, capabilities: ['workspace-guard-v1'] });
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
  const errors = [], results = [];
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    for (const [width, height, light] of [[320, 640, false], [390, 844, false], [430, 932, true]]) {
      const page = await browser.newPage(); page.setDefaultTimeout(8000);
      page.on('pageerror', error => errors.push(error.message));
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.evaluateOnNewDocument(keys => {
        const scope = JSON.stringify([location.origin, 'motion-fixture', 'group-motion']);
        for (const prefix of ['', 'linger.partition.' + scope + '.']) {
          localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'cursor');
          localStorage.setItem(prefix + 'linger.mobile.groupCollapsed.v1', JSON.stringify(keys));
        }
        window.__frames = 0;
        const ES = window.EventSource;
        window.EventSource = class extends ES { constructor(...args) {
          super(...args); this.addEventListener('state', () => window.__frames++);
        } };
      }, keys);
      const head = '.group-head[data-group-key="' + keys[0] + '"]';
      const toggle = () => page.$eval(head, el => el.click());
      const settled = () => page.waitForFunction(() => !document.getElementById('session-list')
        .getAnimations({ subtree: true }).some(a => a.id.startsWith('linger-group-')));
      const finish = async () => {
        await page.$eval('#session-list', el => el.getAnimations({ subtree: true })
          .filter(a => a.id.startsWith('linger-group-')).forEach(a => a.finish()));
        await settled();
      };
      const pauseAt = time => page.$eval('#session-list', (el, time) => el.getAnimations({ subtree: true })
        .filter(a => a.id.startsWith('linger-group-')).forEach(a => { a.pause(); a.currentTime = time; }), time);
      await page.goto('http://127.0.0.1:' + server.address().port + '/#k=mock', { waitUntil: 'domcontentloaded' });
      await page.waitForFunction(() => window.__frames > 0 && document.querySelector('.group-head'));
      if (light) await page.evaluate(() => document.documentElement.dataset.theme = 'light');
      // A click can arrive while list rendering is still locked by touch input.
      // Its animation intent must survive the deferred render.
      const heldTouch = await page.$eval(head, el => { const r = el.getBoundingClientRect(); return { x: r.x + 80, y: r.y + r.height / 2 }; });
      const heldCdp = await page.createCDPSession();
      await heldCdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ ...heldTouch, id: 9 }] });
      await toggle();
      await heldCdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
      await page.waitForFunction(() => document.querySelector('.swipe-wrap')?.getAnimations().some(a => a.id === 'linger-group-item'),
        { timeout: 2000 }).catch(async error => {
          console.error('Deferred touch render:', await page.$$eval('.swipe-wrap', els => ({ rows: els.length,
            animations: els.reduce((sum, el) => sum + el.getAnimations().length, 0) })));
          throw error;
        });
      await settled(); await toggle(); await settled(); await heldCdp.detach();
      const before = await page.$eval(head, el => el.getBoundingClientRect().toJSON());
      await toggle(); await pauseAt(0);
      const entrance = await page.$$eval('.swipe-wrap[data-session-id^="lead-"]', rows => rows.map(el => {
        const a = el.getAnimations().find(a => a.id === 'linger-group-item');
        return { delay: a?.effect.getTiming().delay, opacity: Number(getComputedStyle(el).opacity), height: el.getBoundingClientRect().height };
      }));
      assert.deepEqual(entrance.map(row => row.delay), [150, 182, 214, 246, 278, 310, 342, 342]);
      assert.ok(entrance.every(row => row.opacity === 0 && row.height === 0), 'No first-frame flash or layout jump');
      const after = await page.$eval(head, el => el.getBoundingClientRect().toJSON());
      assert.ok(Math.abs(before.top - after.top) < 1 && before.width === after.width, 'Project header stays still');
      const timeline = [];
      for (const time of [0, 75, 150, 214, 342, 522]) {
        await pauseAt(time);
        timeline.push(await page.$$eval('.swipe-wrap[data-session-id^="lead-"]', rows => ({
          height: rows.reduce((sum, el) => sum + el.getBoundingClientRect().height, 0),
          opacity: rows.map(el => Number(getComputedStyle(el).opacity)) })));
        if (width === 390 && [75, 214, 342].includes(time)) await page.screenshot({ path: path.join(out, 'phone-enter-' + time + 'ms.png') });
      }
      assert.ok(timeline[0].height === 0 && timeline[1].height > 0 && timeline[2].height > timeline[1].height);
      assert.ok(timeline[2].opacity.every(value => value === 0), 'Space opens before content');
      assert.ok(timeline.at(-1).opacity.every(value => value === 1));
      for (let i = 1; i < timeline.length; i++) timeline[i].opacity.forEach((value, j) =>
        assert.ok(value >= timeline[i - 1].opacity[j], 'Stagger never flashes backwards'));
      await finish();
      // Realtime updates retain the actual animated row and apply latest content afterwards.
      await toggle(); await settled(); await toggle(); await pauseAt(180);
      const frameCount = await page.evaluate(() => { window.__motionRow = document.querySelector('[data-session-id="lead-0"]'); return window.__frames; });
      sessions[0].title = 'SSE latest HelloMe ' + width; push();
      await page.waitForFunction(n => window.__frames > n, {}, frameCount);
      assert.equal(await page.evaluate(() => window.__motionRow === document.querySelector('[data-session-id="lead-0"]')), true,
        'SSE preserves live animation nodes');
      assert.equal(await page.$eval('[data-session-id="lead-0"]', el => el.getAnimations().find(a => a.id === 'linger-group-item')?.currentTime), 180);
      await finish();
      await page.waitForFunction(title => document.querySelector('[data-session-id="lead-0"]').textContent.includes(title), {}, sessions[0].title);
      // Reverse a half-folded group without resetting its visual height.
      await toggle(); await pauseAt(220);
      const folded = await page.$eval('[data-session-id="lead-0"]', el => el.getBoundingClientRect().height);
      await toggle(); await pauseAt(0);
      const reversed = await page.$eval('[data-session-id="lead-0"]', el => el.getBoundingClientRect().height);
      assert.ok(folded > 0 && Math.abs(reversed - folded) < 1, 'Rapid reopen resumes from the current height');
      await finish();
      await toggle(); await pauseAt(0);
      assert.ok(await page.$$eval('.swipe-wrap[data-group-leaving]', rows => rows.length === 8 && rows.every(el => el.inert)),
        'Closing rows stay in flow but immediately stop accepting actions');
      await finish();
      assert.equal(await page.$$eval('.swipe-wrap[data-session-id^="lead-"]', rows => rows.length), 0);
      assert.equal(await page.$('.linger-group-ghost'), null);
      // A real touch gesture can start during the entrance; SSE cannot tear it down.
      await toggle(); await pauseAt(180);
      const point = await page.$eval('[data-session-id="lead-0"]', el => { window.__touchRow = el; const r = el.getBoundingClientRect(); return { x: Math.min(r.right - 30, r.x + 230), y: r.y + r.height / 2 }; });
      await page.evaluate(() => {
        window.__touchTrace = [];
        for (const type of ['pointerdown', 'touchstart', 'touchmove']) document.addEventListener(type, e =>
          window.__touchTrace.push({ type, target: e.target.className, id: e.target.closest('[data-session-id]')?.dataset.sessionId,
            connected: window.__touchRow.isConnected }), true);
      });
      const cdp = await page.createCDPSession();
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ ...point, id: 1 }] });
      const n = await page.evaluate(() => window.__frames); push();
      await page.waitForFunction(n => window.__frames > n, {}, n);
      for (const dx of [-15, -45, -90, -140]) await cdp.send('Input.dispatchTouchEvent', {
        type: 'touchMove', touchPoints: [{ x: point.x + dx, y: point.y, id: 1 }] });
      const touchState = await page.evaluate(() => ({ connected: window.__touchRow.isConnected, trace: window.__touchTrace,
        hit: document.elementFromPoint(230, window.__touchRow.getBoundingClientRect().y + 20)?.className }));
      assert.equal(touchState.connected, true, JSON.stringify(touchState));
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await page.waitForFunction(() => document.querySelector('[data-session-id="lead-0"]')?.classList.contains('open')
        && !document.querySelector('.settling'));
      assert.equal(await page.$eval('#chat-screen', el => el.hidden), true, 'Swipe never opens the conversation');
      await page.$eval('[data-session-id="lead-0"]', el => el.click()); // close swipe only
      await cdp.detach();
      // Search is immediate and cancels an obsolete project reveal.
      await toggle(); await settled(); await toggle(); await pauseAt(140);
      await page.$eval('#search', (el, title) => { el.value = title; el.dispatchEvent(new Event('input', { bubbles: true })); }, sessions[0].title);
      assert.equal(await page.$eval('#session-list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
      assert.equal(await page.$$eval('.swipe-wrap', rows => rows.length), 1);
      await page.$eval('#search', el => { el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); });
      await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
      await toggle(); await toggle();
      assert.equal(await page.$eval('#session-list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
      assert.ok(await page.$$eval('.swipe-wrap', rows => rows.every(el => !el.inert && !el.style.length)));
      await page.emulateMediaFeatures([]);
      await page.evaluate(() => document.documentElement.dataset.perf = 'max'); await toggle(); await toggle();
      assert.equal(await page.$eval('#session-list', el => el.getAnimations({ subtree: true }).filter(a => a.id.startsWith('linger-group-')).length), 0);
      results.push({ width, light, rows: 8, interruption: true, SSE: true, nativeTouch: true, reducedMotion: true });
      if (width === 390) await page.screenshot({ path: path.join(out, 'phone-final.png') });
      await page.close();
    }
    assert.deepEqual(errors, []); console.log(JSON.stringify({ ok: true, results, errors, promptsSent: 0 }));
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
