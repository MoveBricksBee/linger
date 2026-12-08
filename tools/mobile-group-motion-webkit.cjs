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



// WebKit engine with native touch input, plus the deferred-touch ordering fixture.
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
(async () => {
  let browser;
  try {
    const live = process.env.LINGER_PHONE_LIVE === '1';
    const publicAssets = process.env.LINGER_PHONE_PUBLIC === '1';
    let origin, token = 'mock', storageKeys = keys, actualFrame, assetCookie;
    let preferenceMetadata = { userId: 'motion-fixture', workspaceId: 'group-motion' };
    if (live) {
      const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8').replace(/^\uFEFF/, ''));
      origin = 'http://127.0.0.1:' + settings.mobileSyncPort; token = settings.mobileSyncToken;
      const state = await (await fetch(origin + '/api/state?k=' + encodeURIComponent(token))).json();
      actualFrame = state;
      if (!publicAssets) {
        const connection = await fetch(origin + '/api/connection?k=' + encodeURIComponent(token));
        preferenceMetadata = connection.ok ? await connection.json() : null;
      }
      storageKeys = [...new Set((state.sessions || []).map(row => String(row.workspace || '').replace(/\\/g, '/').toLowerCase().replace(/\/$/, '')).filter(Boolean)), '__ungrouped__'];
      if (publicAssets) {
        const probe = await fetch(settings.mobileRelayUrl + '/_relay/respond', { method: 'POST',
          headers: { 'content-type': 'application/json', authorization: 'Bearer ' + settings.mobileAccountSession },
          body: JSON.stringify({ id: 'public-ui-assets-' + require('node:crypto').randomUUID() }) });
        assert.equal(probe.status, 404);
        assetCookie = probe.headers.get('set-cookie')?.match(/linger_asset_lane=([^;]+)/)?.[1];
        assert.ok(assetCookie);
        origin = settings.mobileRelayUrl; token = 'public-ui-fixture';
      }
    } else {
      await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
      origin = 'http://127.0.0.1:' + server.address().port;
    }
    browser = await webkit.launch({ headless: true });
    // Keep the API fixture in control across reloads; the notification worker is
    // unrelated to group interactions and can otherwise bypass request routing.
    const context = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
    if (publicAssets) {
      await context.addCookies([{ name: 'linger_asset_lane', value: assetCookie, domain: new URL(origin).hostname,
        path: '/', httpOnly: true, secure: true, sameSite: 'Lax' }]);
      // Exercise the real public HTML/scripts without creating a phone login or
      // changing production data. API responses use a read-only local snapshot.
      await context.route('**/api/**', async route => {
        const pathname = new URL(route.request().url()).pathname;
        await route.fulfill(pathname === '/api/events'
          ? { status: 200, contentType: 'text/event-stream', body: 'event: state\ndata: ' + JSON.stringify(actualFrame) + '\n\n' }
          : { status: 200, contentType: 'application/json', body: JSON.stringify(pathname === '/api/state' ? actualFrame
            : pathname === '/api/connection' ? { ...preferenceMetadata, generation: 1, capabilities: ['workspace-guard-v1'] }
            : { ok: true, clients: [], commands: [], models: [] }) });
      });
    }
    await context.addInitScript(({ keys, engine, metadata }) => {
      try { localStorage.getItem('linger.mobile.clientEngine.v1'); } catch { return; }
      const scope = metadata?.workspaceId && JSON.stringify([location.origin, metadata.userId || 'direct', metadata.workspaceId]);
      for (const prefix of ['', ...(scope ? ['linger.partition.' + scope + '.'] : [])]) {
        localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', engine);
        localStorage.setItem(prefix + 'linger.mobile.groupCollapsed.v1', JSON.stringify(keys));
      }
      window.__touchOrder = [];
      for (const type of ['touchstart', 'touchend', 'click']) document.addEventListener(type, e => {
        if (e.target.closest('.group-head')) window.__touchOrder.push(type);
      }, true);
    }, { keys: storageKeys, engine: live ? 'chatgpt' : 'cursor', metadata: preferenceMetadata });
    const page = await context.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('response', response => {
      if (response.status() === 401 || response.status() === 403)
        console.log(JSON.stringify({ authFixtureResponse: new URL(response.url()).pathname, status: response.status() }));
    });
    await page.goto(origin + (publicAssets ? '/phone/' : '/') + '#k=' + encodeURIComponent(token));
    const groupKey = storageKeys.find(key => /(?:^|[\\/])hellome$/i.test(key));
    assert.ok(groupKey, 'HelloMe is present in the session data');
    const head = '.group-head[data-group-key=' + JSON.stringify(groupKey) + ']';
    const rowSelector = '.swipe-wrap[data-group-key=' + JSON.stringify(groupKey) + ']';
    await page.waitForSelector(head, { timeout: 8000 }).catch(async error => {
      console.log(JSON.stringify({ errors, initialState: await page.evaluate(() => ({
        heads: document.querySelectorAll('.group-head').length,
        listHidden: document.getElementById('list-screen')?.hidden,
        pairHidden: document.getElementById('pair-screen')?.hidden,
        engine: localStorage.getItem('linger.mobile.clientEngine.v1'),
      })) }));
      throw error;
    });
    const pressStates = [];
    for (const theme of ['dark', 'light']) {
      await page.evaluate(theme => {
        document.documentElement.dataset.theme = theme;
        getSelection()?.removeAllRanges();
      }, theme);
      await page.locator(head).scrollIntoViewIfNeeded();
      const box = await page.locator(head).boundingBox();
      await page.mouse.move(box.x + 80, box.y + box.height / 2);
      await page.mouse.down();
      const pressed = await page.locator(head).evaluate(el => ({
        active: el.matches(':active'), opacity: getComputedStyle(el).opacity,
        tapHighlight: getComputedStyle(el).webkitTapHighlightColor,
        background: getComputedStyle(el).backgroundColor,
        contentBackground: getComputedStyle(el.querySelector('.group-head-content')).backgroundColor,
        nameOpacity: getComputedStyle(el.querySelector('.group-name')).opacity,
      }));
      await page.screenshot({ path: path.join(out, 'group-pressed-' + theme + '.png') });
      await page.mouse.move(1, 1); await page.mouse.up();
      console.log(JSON.stringify({ theme, pressed }));
      assert.equal(pressed.active, true);
      assert.equal(pressed.tapHighlight, 'rgba(0, 0, 0, 0)', 'Safari must not paint its native tap overlay');
      assert.equal(pressed.opacity, '1', 'The sticky background must stay opaque while pressed');
      assert.equal(pressed.background, pressed.contentBackground);
      assert.equal(pressed.nameOpacity, '0.7', 'Press feedback belongs to the label');
      assert.equal(await page.locator(head + ' .group-name').evaluate(el => getComputedStyle(el).opacity), '1');
      pressStates.push(theme);
    }
    // Releasing outside also exercises the swipe handler; isolate the native tap
    // checks from that deliberately cancelled press gesture.
    await page.goto('about:blank');
    await page.goto(origin + (publicAssets ? '/phone/' : '/') + '#k=' + encodeURIComponent(token));
    await page.waitForSelector(head, { timeout: 8000 }).catch(async error => {
      await page.screenshot({ path: path.join(out, 'group-press-reload-failure.png') });
      console.log(JSON.stringify(await page.evaluate(() => ({
        heads: document.querySelectorAll('.group-head').length,
        listHidden: document.getElementById('list-screen')?.hidden,
        pairHidden: document.getElementById('pair-screen')?.hidden,
        scriptCount: document.scripts.length,
      }))));
      throw error;
    });
    const settle = () => page.waitForFunction(() => !document.getElementById('session-list')
      .getAnimations({ subtree: true }).some(a => a.id.startsWith('linger-group-')));
    const animateCount = () => page.evaluate(() => document.getElementById('session-list').getAnimations({ subtree: true })
      .filter(a => a.id.startsWith('linger-group-')).length);
    await page.tap(head);
    await page.waitForFunction(() => document.getElementById('session-list').getAnimations({ subtree: true }).some(a => a.id === 'linger-group-item'), { timeout: 2000 });
    const delays = await page.evaluate(selector => [...document.querySelectorAll(selector)]
      .map(el => el.getAnimations().find(a => a.id === 'linger-group-item')?.effect.getTiming().delay), rowSelector);
    assert.ok(delays.length > 0);
    assert.deepEqual(delays, delays.map((_, index) => 150 + Math.min(index * 32, 192)));
    await settle(); await page.tap(head); await settle();
    await page.evaluate(selector => {
      const el = document.querySelector(selector), point = { identifier: 7, clientX: 80, clientY: el.getBoundingClientRect().top + 20 };
      const start = new Event('touchstart', { bubbles: true });
      Object.defineProperty(start, 'touches', { value: [point] }); el.dispatchEvent(start);
      el.click();
      const end = new Event('touchend', { bubbles: true });
      Object.defineProperty(end, 'changedTouches', { value: [point] }); el.dispatchEvent(end);
    }, head);
    await page.waitForFunction(() => document.getElementById('session-list').getAnimations({ subtree: true })
      .some(a => a.id === 'linger-group-item'), { timeout: 2000 });
    await settle();
    const rowCount = await page.locator(rowSelector).count();
    assert.equal(rowCount, delays.length);
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.tap(head); await page.tap(head);
    assert.equal(await animateCount(), 0, 'Reduced motion intentionally skips animation');
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, liveService: live, publicAssets, apiFixture: publicAssets, engine: 'WebKit', nativeTap: true, deferredTouchRender: true, pressStates, delays, rowCount,
      touchOrder: await page.evaluate(() => window.__touchOrder), reducedMotion: true, errors, promptsSent: 0 }));
  } finally {
    if (browser) await browser.close();
    for (const res of streams) res.end();
    if (server.listening) { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
