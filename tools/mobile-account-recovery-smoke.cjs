// Real eight-second retry + native WebKit touch. All identities are isolated fixtures.
'use strict';
const assert = require('node:assert/strict'), http = require('node:http'), fs = require('node:fs'), path = require('node:path');
const { pathToFileURL } = require('node:url');
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(check) { const end = Date.now() + 15000; while (!check()) { if (Date.now() > end) throw Error('Fixture condition timed out'); await pause(50); } }
(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname,'../src-tauri/src/mobile/web')), streams = new Set(), connections = { a: 0, b: 0 }, errors = [], cancelledStreams = new Set();
  let offlineB = true, inspectOfflineA = false, loginCalls = 0;
  const frame = key => ({ sessions: [{ id: 's1', title: key + ' 会话', platform: 'cursor', workspace: 'C:/workspace/linger', lastTs: Date.now(), messageCount: 0 }],
    waitSnapshot: { sessionRuntimeStatuses: {}, sessionFronts: {}, sessionQueueCounts: {} }, composerLive: {}, busyAuto: { sessions: {}, pending: [] }, ts: Date.now() });
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://fixture');
    const json = (status, value) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(value)); };
    if (url.pathname === '/_account/me') {
      const key = String(req.headers.authorization || '').replace('Bearer phone-', '');
      if (inspectOfflineA && key === 'a') return json(503, { ok: false });
      return json(200, { ok: true, kind: 'phone', userId: 'user-' + key, email: key + '@example.com' });
    }
    if (url.pathname === '/_account/login') {
      loginCalls++; let raw = ''; for await (const chunk of req) raw += chunk;
      const body = JSON.parse(raw); await pause(750);
      if (body.password !== 'fixture-password') return json(401, { ok: false, error: '邮箱或密码不正确' });
      return json(200, { ok: true, token: 'phone-' + body.email.split('@')[0] });
    }
    const key = url.searchParams.get('s')?.replace('phone-', '') || 'a';
    if (url.pathname === '/api/connection') {
      connections[key]++;
      if (key === 'b' && offlineB) return json(503, { ok: false });
      return json(200, { ok: true, userId: 'user-' + key, workspaceId: 'workspace-' + key, generation: 1, capabilities: ['workspace-guard-v1'] });
    }
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
      return res.write('event: state\ndata: ' + JSON.stringify(frame(key)) + '\n\n');
    }
    if (url.pathname.startsWith('/api/')) return json(200, url.pathname === '/api/state' ? frame(key) : { ok: true, clients: [], commands: [], models: [] });
    const asset = shell.resources.get(url.pathname === '/' || url.pathname === '/phone/' ? '/index.html' : url.pathname);
    if (!asset) return json(404, { ok: false }); res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port, browser = await webkit.launch({ headless: true });
  try {
    const context = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
    const observe = async page => {
      const pageStreams = new Set();
      page.on('request', request => {
        const url = new URL(request.url());
        if (url.origin === origin && url.pathname === '/api/events') pageStreams.add(url.pathname + url.search);
      });
      const cancelPageStreams = () => { for (const route of pageStreams) cancelledStreams.add(route); pageStreams.clear(); };
      page.on('framenavigated', frame => { if (frame === page.mainFrame()) cancelPageStreams(); });
      page.on('close', cancelPageStreams);
      page.on('console', event => {
        const prefix = 'fixture-sse-close:';
        if (!event.text().startsWith(prefix)) return;
        const url = new URL(event.text().slice(prefix.length));
        if (url.origin === origin && url.pathname === '/api/events') cancelledStreams.add(url.pathname + url.search);
      });
      await page.addInitScript(() => {
        const close = EventSource.prototype.close;
        EventSource.prototype.close = function () {
          console.debug('fixture-sse-close:' + this.url);
          return close.call(this);
        };
      });
      page.on('pageerror', error => errors.push({ message: error.message, stack: error.stack || '' }));
      page.on('requestfailed', request => {
        const url = new URL(request.url());
        if (url.origin === origin && url.pathname === '/api/events' && request.failure()?.errorText === 'Load request cancelled') cancelledStreams.add(url.pathname + url.search);
      });
    };
    const page = await context.newPage(); await observe(page);
    await page.goto(origin + '/phone/#s=phone-b', { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('电脑离线'));
    await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (_, accounts) => accounts.push({ id: 'a', userId: 'user-a', email: 'a@example.com', label: '', token: 'phone-a', status: 'saved', lastUsedAt: 0 }));
    });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('电脑离线'));
    const before = connections.b;
    await page.locator('#account-login-email').pressSequentially('b@example.com', { delay: 70 });
    await page.locator('#account-login-pass').fill('still-typing');
    await page.evaluate(() => { window.__originalLogin = document.getElementById('account-login-email'); });
    await until(() => connections.b > before);
    assert.equal(await page.locator('#account-login-email').inputValue(), 'b@example.com');
    assert.equal(await page.locator('#account-login-pass').inputValue(), 'still-typing');
    assert.equal(await page.evaluate(() => window.__originalLogin === document.getElementById('account-login-email')), true);
    offlineB = false; const beforeOnline = connections.b;
    await until(() => connections.b > beforeOnline);
    assert.equal(await page.locator('#account-login-pass').inputValue(), 'still-typing');
    assert.equal(await page.locator('#pair-screen').evaluate(el => el.hidden), false, 'Recovery never navigates away from an edited login');
    assert.equal(await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      const saved = JSON.stringify([await db.meta(), await db.accounts(), ...Object.values(localStorage)]);
      return saved.includes('still-typing');
    }), false, 'The typed password remains in memory only');
    await page.locator('#account-login-email').fill('');
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('请输入登录邮箱'));
    assert.equal(loginCalls, 0);
    await page.setViewportSize({ width: 390, height: 420 });
    await page.waitForFunction(() => document.getElementById('app').getBoundingClientRect().height <= 420);
    await page.locator('#account-login-email').fill('invalid-email');
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('邮箱格式不正确'));
    assert.equal(loginCalls, 0, 'Invalid email gives feedback without silently suppressing submit');
    assert.equal(await page.locator('#account-login-email').getAttribute('aria-invalid'), 'true');
    const feedbackBounds = await page.locator('#account-err').boundingBox();
    assert.ok(feedbackBounds.y >= 0 && feedbackBounds.y + feedbackBounds.height <= 421, 'Validation stays visible with a keyboard-sized viewport');
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator('#account-login-email').fill('b@example.com');
    await page.locator('#account-login-pass').fill('');
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('请输入密码'));
    assert.equal(loginCalls, 0);
    await page.locator('#account-login-pass').fill('still-typing');
    await page.evaluate(async () => {
      let ready; const registered = new Promise(resolve => { ready = resolve; });
      navigator.locks.request('linger-account-operation-v1', () => { ready(); return new Promise(resolve => { window.__releaseFixtureLock = resolve; }); });
      await registered;
    });
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('正在等待账号处理'));
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('另一个页面正在登录或切换账号'), { timeout: 20000 });
    assert.equal(loginCalls, 0, 'A blocked operation times out before sending credentials');
    assert.equal(await page.locator('#account-login-pass').inputValue(), 'still-typing');
    await page.evaluate(() => window.__releaseFixtureLock());
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.querySelector('#account-login button[type="submit"]').disabled && document.getElementById('account-err').dataset.state === 'pending');
    await page.waitForFunction(() => document.getElementById('account-err').textContent.includes('邮箱或密码不正确'));
    assert.equal(await page.locator('#account-login-pass').inputValue(), 'still-typing');
    await page.locator('#account-login-pass').fill('fixture-password');
    await page.locator('#account-login button[type="submit"]').tap();
    await page.evaluate(() => document.querySelector('#account-login button[type="submit"]').click());
    await page.waitForFunction(() => !document.getElementById('list-screen').hidden && document.getElementById('mobile-account-entry').textContent === 'b@example.com');
    assert.equal(loginCalls, 2, 'Two rapid clicks cause one successful login request');
    async function pick(email) {
      await page.waitForFunction(() => document.getElementById('mobile-account-panel')?.getAttribute('aria-busy') === 'false');
      await page.locator('#mobile-account-entry').tap();
      await page.locator('#account-switch-btn').tap();
      await page.waitForFunction(() => document.getElementById('mobile-account-panel')?.open && document.getElementById('mobile-account-panel')?.getAttribute('aria-busy') === 'false');
      await page.locator('.account-select').filter({ hasText: email }).tap();
    }
    await pick('a@example.com');
    await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'a@example.com' && !document.getElementById('list-screen').hidden);
    assert.equal(loginCalls, 2, 'Switching saved accounts does not log in again');
    await page.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (_, accounts) => { accounts.find(row => row.email === 'b@example.com').status = 'reauth_required'; });
    });
    await page.reload({ waitUntil: 'domcontentloaded' }); await page.waitForSelector('.session-item');
    await pick('b@example.com');
    await page.waitForFunction(() => !document.getElementById('pair-screen').hidden);
    assert.equal(await page.locator('#account-login-email').inputValue(), 'b@example.com');
    await page.locator('#account-login-pass').fill('fixture-password');
    await page.locator('#account-login button[type="submit"]').tap();
    await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'b@example.com' && !document.getElementById('list-screen').hidden);
    assert.equal(loginCalls, 3, 'Reauthentication activates the account chosen by touch');
    inspectOfflineA = true; await pick('a@example.com');
    await page.waitForFunction(() => document.querySelector('[data-account-error]').textContent.includes('检查登录态'));
    assert.equal(await page.locator('#mobile-account-entry').textContent(), 'b@example.com');
    inspectOfflineA = false;
    await page.locator('.account-select').filter({ hasText: 'a@example.com' }).tap();
    await page.waitForFunction(() => document.getElementById('mobile-account-entry').textContent === 'a@example.com' && !document.getElementById('list-screen').hidden);
    await context.close();
    // A gate with no input still reconnects automatically once its desktop returns.
    offlineB = true;
    const idleContext = await browser.newContext({ ...devices['iPhone 13'], serviceWorkers: 'block' });
    const idle = await idleContext.newPage(); await observe(idle);
    await idle.goto(origin + '/phone/#s=phone-b', { waitUntil: 'domcontentloaded' });
    await idle.waitForFunction(() => document.getElementById('account-err').textContent.includes('电脑离线'));
    offlineB = false;
    await idle.waitForFunction(() => !document.getElementById('list-screen').hidden && document.getElementById('mobile-account-entry').textContent === 'b@example.com', { timeout: 15000 });
    assert.equal(loginCalls, 3, 'An idle offline gate reconnects with its saved credential');
    await idle.evaluate(async () => {
      const db = await LingerAccountStore.AccountStore.open();
      await db.identity(null, (_, accounts) => { accounts.find(row => row.email === 'b@example.com').status = 'reauth_required'; });
    });
    offlineB = true;
    await idle.reload({ waitUntil: 'domcontentloaded' });
    await idle.waitForFunction(() => !document.getElementById('pair-screen').hidden);
    await idle.locator('#mobile-account-entry').tap();
    await idle.locator('#account-switch-btn').tap();
    await idle.locator('.account-select').filter({ hasText: 'b@example.com' }).tap();
    await idle.locator('#account-login-pass').fill('fixture-password');
    await idle.locator('#account-login button[type="submit"]').tap();
    await idle.waitForFunction(() => document.getElementById('account-err').textContent.includes('账号密码已验证。') && document.getElementById('account-err').textContent.includes('电脑离线'));
    assert.equal(loginCalls, 4, 'Correct credentials remain explicit when the desktop is offline');
    offlineB = false;
    await idle.waitForFunction(() => !document.getElementById('list-screen').hidden, { timeout: 15000 });
    // WebKit sometimes reports closing an in-flight EventSource as a native
    // access-control notice. Accept only stackless notices for the exact same
    // same-origin stream also reported as cancelled; keep every JS exception.
    const expectedCancellation = error => !error.stack && error.message.endsWith(' due to access control checks.')
      && [...cancelledStreams].some(route => error.message.includes(route));
    const unexpectedErrors = errors.filter(error => !expectedCancellation(error));
    assert.deepEqual(unexpectedErrors, []);
    const out = path.resolve(__dirname, '../.linger-recon/mobile-account-recovery-20261102'); fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'webkit-result.json'), JSON.stringify({ ok: true, connections, loginCalls, unexpectedErrors, cancelledStreamNotices: errors.filter(expectedCancellation) }, null, 2));
    console.log('PASS WebKit: retry preserves inputs; visible email/password validation; pending feedback; bounded lock wait; native login taps and duplicate-submit guard; saved/expired account switching; network rollback and idle recovery');
  } finally { await browser.close(); for (const stream of streams) stream.end(); server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
