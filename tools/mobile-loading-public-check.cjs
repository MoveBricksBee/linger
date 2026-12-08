// Real public resources in iPhone WebKit; API fixture uses a read-only local snapshot.
// Never logs in, sends a chat, or changes production account state.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
(async () => {
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const local = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const metadata = await (await fetch(local + '/api/connection?k=' + encodeURIComponent(settings.mobileSyncToken), { signal: AbortSignal.timeout(10000) })).json();
  const query = new URLSearchParams({ k: settings.mobileSyncToken, workspaceId: metadata.workspaceId, generation: metadata.generation });
  const response = await fetch(local + '/api/state?' + query, { signal: AbortSignal.timeout(10000) });
  assert.equal(response.status, 200);
  const frame = await response.json(), errors = [], assets = [], calls = [];
  assert.ok(frame.sessions.length > 0);
  const browser = await webkit.launch({ headless: true });
  try {
    for (const fallback of [false, true]) {
      const context = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
      await context.addInitScript(() => localStorage.setItem('linger.mobile.accountSession', 'loading-fixture'));
      await context.route('**/_account/me', route => route.fulfill({ status: 200, contentType: 'application/json',
        body: JSON.stringify({ ok: true, userId: 'loading-fixture', email: 'loading@example.com', kind: 'phone' }) }));
      await context.route('**/api/**', async route => {
        const url = new URL(route.request().url()); calls.push({ path: url.pathname, fallback });
        if (url.pathname !== '/api/connection') {
          assert.equal(url.searchParams.get('workspaceId'), metadata.workspaceId);
          assert.equal(url.searchParams.get('generation'), String(metadata.generation));
        }
        if (url.pathname === '/api/events') return route.fulfill(fallback
          ? { status: 503, contentType: 'application/json', body: '{"ok":false}' }
          : { status: 200, contentType: 'text/event-stream', body: 'event: state\ndata: ' + JSON.stringify(frame) + '\n\n' });
        return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(url.pathname === '/api/connection'
          ? { ...metadata, userId: 'loading-fixture' } : url.pathname === '/api/state' ? frame : { ok: true, clients: [], models: [], commands: [] }) });
      });
      const page = await context.newPage();
      page.on('pageerror', error => errors.push(error.message));
      page.on('response', response => { const url = new URL(response.url());
        if (url.pathname.endsWith('.js')) assets.push({ path: url.pathname, status: response.status(), version: response.headers()['x-linger-phone-version'] }); });
      await page.goto(settings.mobileRelayUrl + '/phone/', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item', { timeout: 20000 });
      await page.waitForFunction(() => !document.querySelector('.skel-list') && document.getElementById('flight-overlay').hidden);
      assert.equal(await page.locator('#list-screen').evaluate(node => node.hidden), false);
      const out = path.resolve(__dirname, '../.linger-recon/mobile-loading-20261102');
      fs.mkdirSync(out, { recursive: true });
      await page.screenshot({ path: path.join(out, fallback ? 'public-webkit-http-fallback.png' : 'public-webkit-loaded.png') });
      await context.close();
    }
    assert.deepEqual(errors, []);
    assert.ok(assets.every(asset => asset.status === 200 && asset.version));
    console.log(JSON.stringify({ ok: true, sessions: frame.sessions.length, modes: ['SSE', 'HTTP fallback'], errors, assets, calls }));
  } finally { await browser.close(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
