// Isolated request races plus real page lifecycle/notification wiring. No model prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
const { spawn } = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP_PATH || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const start = source.indexOf('  let stateProbeInFlight =');
const end = source.indexOf('\n  function ensureStatePoll()', start);
assert.ok(start > 0 && end > start);
const deferred = () => { let resolve, reject; const promise = new Promise((a, b) => { resolve = a; reject = b; }); return { promise, resolve, reject }; };
const response = (value, status = 200) => ({ ok: status === 200, status, json: async () => value });
async function requestRaces() {
  const requests = [], applied = [], dead = [], timers = new Set();
  const g = { authDead: false, context: { stopped: false }, document: { hidden: false }, decisionNeedsRefresh: false,
    es: null, EventSource: { OPEN: 1 }, frame: {}, view: null, transcriptErrorFor: '',
    probeFails: 0, offlineToasted: false, everConnected: true, AbortController,
    withAuth: value => value, fetch: (_url, options) => {
      const request = { ...deferred(), signal: options.signal }; requests.push(request); return request.promise;
    }, setTimeout: fn => { timers.add(fn); return fn; }, clearTimeout: fn => timers.delete(fn),
    applyStateFrame: value => applied.push(value), $: () => null,
    showAuthDead: status => dead.push(status), showToast() {}, setConn() {}, revealConn() {},
  };
  vm.createContext(g); vm.runInContext(source.slice(start, end) + '\nthis.probe = probeState;', g);
  const first = g.probe(true);
  const second = g.probe(true);
  assert.equal(requests.length, 2, 'Foreground refresh bypasses the suspended request');
  assert.ok(requests[0].signal.aborted, 'Superseded network request is cancelled');
  requests[0].resolve(response('stale'));
  await first;
  await g.probe();
  assert.equal(requests.length, 2, 'Old finally cannot unlock a newer in-flight request');
  requests[1].resolve(response('fresh')); await second;
  assert.deepEqual(applied, ['fresh'], 'Even a transport ignoring abort cannot apply stale state');

  const slowBody = deferred(), oldBody = g.probe(true);
  requests.at(-1).resolve({ ok: true, status: 200, json: () => slowBody.promise });
  await Promise.resolve();
  const current = g.probe(true);
  slowBody.resolve('late JSON body'); await oldBody;
  requests.at(-1).resolve(response('newer')); await current;
  assert.deepEqual(applied, ['fresh', 'newer'], 'JSON decoding also checks request ownership');

  const staleAuth = g.probe(true), authRequest = requests.at(-1);
  const stillCurrent = g.probe(true);
  authRequest.resolve(response(null, 401)); await staleAuth;
  assert.deepEqual(dead, [], 'A retired request cannot expire the active page');
  requests.at(-1).resolve(response('after stale auth')); await stillCurrent;
  const failed = g.probe(true), failedRequest = requests.at(-1);
  const recovered = g.probe(true);
  failedRequest.reject(Error('late network error')); await failed;
  assert.equal(g.probeFails, 0, 'Retired errors do not mark the new connection offline');
  requests.at(-1).resolve(response('recovered')); await recovered;

  const actualAuth = g.probe(true); requests.at(-1).resolve(response(null, 403)); await actualAuth;
  assert.deepEqual(dead, [403], 'Current authorization errors retain existing behavior');
  const stopped = g.probe(true); g.context.stopped = true;
  requests.at(-1).resolve(response('wrong account')); await stopped;
  assert.ok(!applied.includes('wrong account'), 'Disposed account contexts never repaint');
  assert.equal(timers.size, 0, 'Every completed/superseded request clears its timer');
  console.log('PASS: foreground preemption, late responses/body/errors, in-flight ownership, auth and context disposal');
}

async function browserWiring() {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let output = '';
      const timer = setTimeout(() => reject(Error('Mock startup: ' + output)), 10000);
      mock.once('error', error => { clearTimeout(timer); reject(error); });
      mock.once('exit', code => { clearTimeout(timer); reject(Error('Mock exited: ' + code)); });
      mock.stderr.on('data', chunk => { output += chunk; });
      mock.stdout.on('data', chunk => {
        output += chunk; const match = output.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true,
      windowsHide: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.on('pageerror', error => errors.push(error.message));
    page.setDefaultTimeout(10000);
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.setRequestInterception(true);
    page.on('request', req => {
      const route = new URL(req.url()).pathname;
      if (route === '/' && process.env.LINGER_MOBILE_INDEX_PATH) return req.respond({ status: 200, contentType: 'text/html', body: fs.readFileSync(process.env.LINGER_MOBILE_INDEX_PATH) });
      if (route === '/app.css' && process.env.LINGER_MOBILE_CSS_PATH) return req.respond({ status: 200, contentType: 'text/css', body: fs.readFileSync(process.env.LINGER_MOBILE_CSS_PATH) });
      if (new URL(req.url()).pathname === '/app.js') {
        req.respond({ status: 200, contentType: 'text/javascript', body: source.replace(
          'window.lingerStartMobile = async function (context) {',
          'window.lingerStartMobile = async function (context) { globalThis.__mobileContext = context;') });
      } else req.continue();
    });
    await page.evaluateOnNewDocument(() => {
      // No state events: the refresh must work without waiting for SSE recovery.
      window.EventSource = class extends EventTarget {
        static OPEN = 1; static CLOSED = 2; static CONNECTING = 0;
        constructor() { super(); this.readyState = 1; queueMicrotask(() => this.onopen?.()); }
        close() { this.readyState = 2; }
      };
      const nativeFetch = window.fetch.bind(window);
      window.__stateRequests = 0;
      window.fetch = async (url, options) => {
        if (new URL(url, location.href).pathname === '/api/state') {
          window.__stateRequests++;
          if (window.__stateOffline) return new Response('{}', { status: 503 });
          if (window.__holdNextState) {
            window.__holdNextState = false;
            const stale = await (await nativeFetch(url, options)).text();
            return new Promise(resolve => { window.__releaseStaleState = () => resolve(new Response(stale, { status: 200 })); });
          }
        }
        return nativeFetch(url, options);
      };
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item[data-session-id="s3"]');
    await page.waitForFunction(() => !!__mobileContext.hooks);
    assert.match(await page.$eval('.session-item[data-session-id="s3"]', el => el.textContent), /回复中/);
    await page.evaluate(() => { __holdNextState = true; dispatchEvent(new Event('online')); });
    await page.waitForFunction(() => typeof __releaseStaleState === 'function');
    await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's3' }) }));
    const before = await page.evaluate(() => __stateRequests), began = Date.now();
    await page.evaluate(() => { Object.defineProperty(document, 'hidden', { configurable: true, value: false }); document.dispatchEvent(new Event('visibilitychange')); });
    await page.waitForFunction(() => document.querySelector('.session-item[data-session-id="s3"]').textContent.includes('等待回复'), { timeout: 2000 });
    assert.ok(await page.evaluate(n => __stateRequests > n, before), 'Resume starts a new HTTP refresh immediately');
    const elapsedMs = Date.now() - began;
    await page.evaluate(() => __releaseStaleState());
    // Wait for the discarded response to settle through the account fetch wrapper.
    await page.evaluate(() => new Promise(resolve => setTimeout(resolve, 100)));
    assert.match(await page.$eval('.session-item[data-session-id="s3"]', el => el.textContent), /等待回复/);

    const notificationBefore = await page.evaluate(() => __stateRequests);
    const opened = await page.evaluate(() => __mobileContext.hooks.openSession('s3'));
    assert.equal(opened, true);
    await page.waitForFunction(n => __stateRequests > n, {}, notificationBefore);
    await page.waitForSelector('#chat-screen:not([hidden])');
    await page.evaluate(() => { __stateOffline = true; });
    assert.equal(await page.evaluate(() => __mobileContext.hooks.openSession('bulk-a0')), null,
      'A stale list during reconnection must not discard a notification');
    await page.evaluate(() => { __stateOffline = false; });
    await page.evaluate(() => fetch('/mock/bulk', { method: 'POST', body: '{}' }));
    assert.equal(await page.evaluate(() => __mobileContext.hooks.openSession('bulk-a0')), true,
      'Notification refresh discovers a session missing from the cached list');
    await page.waitForFunction(() => document.getElementById('chat-title').textContent === 'alpha 任务 1');
    const pageshowBefore = await page.evaluate(() => __stateRequests);
    await page.evaluate(() => dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })));
    await page.waitForFunction(n => __stateRequests > n, {}, pageshowBefore);

    await page.evaluate(async () => {
      const { userId, workspaceId } = LingerMobileAccounts.notificationContext();
      const hooks = __mobileContext.hooks, openSession = hooks.openSession;
      let entered, release;
      const started = new Promise(resolve => { entered = resolve; });
      const paused = new Promise(resolve => { release = resolve; });
      hooks.openSession = async id => {
        if (id === 's1') { entered(); await paused; }
        return openSession(id);
      };
      const older = LingerMobileAccounts.notification({ userId, workspaceId, notificationId: 'older-click', sessionId: 's1' });
      try {
        await Promise.race([started, older.then(() => { throw Error('The first notification never reached the session'); })]);
        await LingerMobileAccounts.notification({ userId, workspaceId, notificationId: 'newer-click', sessionId: 's2' });
      } finally {
        release();
        await older;
        hooks.openSession = openSession;
      }
    });
    await page.waitForFunction(() => history.state?.view === 's2');
    await page.$eval('#back-btn', button => button.click());
    await page.waitForFunction(() => !history.state?.view && !document.getElementById('list-screen').hidden);
    await page.$eval('#status-filter [data-status="all"]', button => button.click());
    await page.evaluate(async () => {
      await fetch('/mock/reset', { method: 'POST' });
      dispatchEvent(new Event('online'));
    });
    await page.waitForFunction(() => document.querySelector('.session-item[data-session-id="s3"]')?.textContent.includes('回复中'));
    await page.evaluate(async () => {
      const { userId, workspaceId } = LingerMobileAccounts.notificationContext();
      await LingerMobileAccounts.notification({ userId, workspaceId, notificationId: 'before-waiting-frame', sessionId: 's3' });
    });
    await page.waitForFunction(() => history.state?.view === 's3');
    await page.evaluate(async () => {
      await fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's3' }) });
      dispatchEvent(new Event('online'));
    });
    await page.waitForFunction(() => document.getElementById('chat-screen').hidden || !document.getElementById('wait-bar').hidden);
    assert.equal(await page.evaluate(() => history.state?.view), 's3',
      'The completion frame must not send a notification-opened chat back to the list');
    assert.deepEqual(errors, []);
    console.log(JSON.stringify({ ok: true, resumedWithinMs: elapsedMs, sseStateEvents: 0,
      notificationRefresh: true, newNotificationSession: true, bfcacheRefresh: true,
      latestNotificationOpened: true, keptNotificationViewOnCompletion: true,
      lateBackgroundFrameIgnored: true, physicalPhoneTest: false }));
  } finally {
    try { if (browser) await browser.close(); }
    finally {
      if (mock.exitCode === null) {
        const exited = new Promise(resolve => mock.once('exit', resolve));
        mock.kill(); await exited;
      }
    }
  }
}
(async () => { await requestRaces(); await browserWiring(); })().catch(error => { console.error(error); process.exitCode = 1; });
