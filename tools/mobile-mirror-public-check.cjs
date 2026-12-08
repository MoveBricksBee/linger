// Public phone assets in iPhone WebKit, replaying a read-only desktop snapshot.
// Does not log in, submit prompts, reconnect clients or mutate production views.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
const hash = bytes => crypto.createHash('sha256').update(bytes).digest('hex');
(async () => {
  const id = process.argv[2];
  assert.ok(id, 'Pass the existing session ID to replay');
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const local = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const metadata = await (await fetch(local + '/api/connection?k=' + encodeURIComponent(settings.mobileSyncToken))).json();
  const query = new URLSearchParams({ k: settings.mobileSyncToken, workspaceId: metadata.workspaceId, generation: metadata.generation });
  const read = async (route, body) => {
    const response = await fetch(local + route + (route.includes('?') ? '&' : '?') + query,
      { signal: AbortSignal.timeout(15000), ...(body ? { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}) });
    const value = await response.json();
    assert.equal(response.status, 200, 'Read-only local snapshot is available: ' + route + ' ' + (body?.kind || '') + ' ' + (value.error || ''));
    return value;
  };
  const saved = await read('/api/state?view=' + encodeURIComponent(id));
  assert.equal(saved.activeSession?.id, id);
  const archive = await read('/api/mirror/archive', { composerId: id, kind: 'native' });
  assert.ok(archive.steps?.length);
  const snapshot = { composerId: id, steps: archive.steps, order: archive.steps.map(step => step.bubbleId), totalSteps: archive.totalSteps };
  const frame = view => ({ ...saved, activeSession: view === id ? saved.activeSession : null, viewSessionId: view || null, ts: Date.now() });
  const errors = [], assets = [], writes = [], routeErrors = [];
  let failedHistory = true, viewReads = 0, recoverReads = 0;
  const browser = await webkit.launch({ headless: true });
  try {
    const context = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
    await context.addInitScript(() => localStorage.setItem('linger.mobile.accountSession', 'mirror-fixture'));
    await context.route('**/_account/me', route => route.fulfill({ status: 200, contentType: 'application/json',
      body: JSON.stringify({ ok: true, userId: 'mirror-fixture', email: 'mirror@example.com', kind: 'phone' }) }));
    await context.route('**/api/**', async route => {
      try {
      const request = route.request(), url = new URL(request.url());
      const json = (body, status = 200) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
      if (/\/api\/(reply|send|.*create)$/.test(url.pathname)) { writes.push(url.pathname); return json({ ok: false }, 400); }
      if (url.pathname === '/api/connection') return json({ ...metadata, userId: 'mirror-fixture' });
      if (url.pathname === '/api/events') return route.fulfill({ status: 200, contentType: 'text/event-stream', body: 'event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n' });
      if (url.pathname === '/api/view' || url.pathname === '/api/state') {
        const post = url.pathname === '/api/view';
        const view = post ? request.postDataJSON().sessionId : url.searchParams.get('view');
        if (view) {
          viewReads++;
          if (failedHistory) return json({ ok: false, error: 'fixture history temporarily unavailable' }, 503);
          recoverReads++;
        }
        return json(post ? { ok: true, frame: frame(view) } : frame(view));
      }
      if (url.pathname === '/api/mirror/subscribe' || url.pathname === '/api/mirror/get') return json(snapshot);
      if (url.pathname === '/api/mirror/archive') {
        const body = request.postDataJSON();
        assert.equal(body.composerId, id);
        if (body.kind === 'native') return json(archive);
        // The replay owns a frozen generation; the desktop's small archive
        // cache may be evicted by other active chats during this check. Keep
        // exact row revisions, without forwarding this replay's generation.
        const { sourceGeneration, ...localBody } = body;
        return json({ ...await read('/api/mirror/archive', localBody), sourceGeneration: archive.sourceGeneration });
      }
      return json({ ok: true, models: [], commands: [], clients: [] });
      } catch (error) {
        routeErrors.push(error.message);
        await route.fulfill({ status: 503, contentType: 'application/json', body: '{"ok":false,"error":"snapshot fixture read failed"}' });
      }
    });
    const page = await context.newPage();
    page.on('pageerror', error => errors.push(error.message));
    page.on('response', async response => {
      const name = new URL(response.url()).pathname.slice(1);
      if (['app.js', 'app.css'].includes(name)) assets.push({ name, status: response.status(), version: response.headers()['x-linger-phone-version'], hash: hash(await response.body()) });
    });
    await page.goto(settings.mobileRelayUrl + '/phone/', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item');
    await page.locator('#engine-more').click();
    await page.locator('#engine-more-menu [data-engine="chatgpt"]').click();
    if (await page.locator('#chat-screen').evaluate(node => !node.hidden)) await page.locator('#back-btn').click();
    await page.locator('#status-filter [data-status="all"]').click();
    await page.locator('#session-list .group-head.collapsed').evaluateAll(nodes => nodes.forEach(node => node.click()));
    await page.locator('.session-item[data-session-id="' + id + '"]').click();
    await page.waitForSelector('#chat-load-error:not([hidden])');
    failedHistory = false;
    await page.waitForFunction(() => document.getElementById('chat-load-error').hidden && document.querySelectorAll('#messages .msg').length > 0, null, { timeout: 10000 });
    await page.waitForSelector('#turn-live .turn-live-outcomes');
    const result = await page.evaluate(() => ({
      messages: document.querySelectorAll('#messages .msg').length,
      outcomes: document.querySelector('#turn-live .turn-live-outcomes').textContent,
      visibleErrors: document.querySelectorAll('#turn-live .turn-step-state--error').length,
      latestReplyVisible: !!document.querySelector('#turn-live .turn-step--text'),
      overflow: document.documentElement.scrollWidth > innerWidth + 1,
    }));
    assert.equal(result.messages, saved.activeSession.messages.length);
    assert.ok(result.outcomes.includes('条命令完成') && result.outcomes.includes('条命令未成功'));
    assert.ok(result.latestReplyVisible);
    assert.equal(result.overflow, false);
    assert.ok(recoverReads > 0);
    for (const asset of assets) {
      assert.equal(asset.status, 200);
      assert.equal(asset.hash, hash(fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web', asset.name))));
    }
    assert.equal(assets.length, 2);
    assert.deepEqual(errors, []); assert.deepEqual(writes, []);
    assert.deepEqual(routeErrors, []);
    const out = path.resolve(__dirname, '../.linger-recon/phone-mirror-failure');
    fs.mkdirSync(out, { recursive: true });
    await page.waitForFunction(() => document.getElementById('toast').hidden, null, { timeout: 5000 });
    // Font transfer latency must not turn an otherwise verified recovery into
    // an unbounded screenshot wait. System fallback fonts remain legible.
    await page.addStyleTag({ content: '* { font-family: system-ui, sans-serif !important; }' });
    const previousFontWait = process.env.PW_TEST_SCREENSHOT_NO_FONTS_READY;
    process.env.PW_TEST_SCREENSHOT_NO_FONTS_READY = '1';
    try { await page.screenshot({ path: path.join(out, 'public-webkit-recovered.png') }); }
    finally {
      if (previousFontWait === undefined) delete process.env.PW_TEST_SCREENSHOT_NO_FONTS_READY;
      else process.env.PW_TEST_SCREENSHOT_NO_FONTS_READY = previousFontWait;
    }
    const report = { ok: true, engine: 'iPhone WebKit', result, assets, viewReads, recoverReads, errors, promptsSent: writes.length, transport: 'isolated snapshot replay; public assets' };
    fs.writeFileSync(path.join(out, 'public-webkit.json'), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally { await browser.close(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
