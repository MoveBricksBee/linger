// Real phone resources with controlled history responses. No desktop IPC or business sends.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const crypto = require('node:crypto');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const out = path.resolve(process.argv.find(arg => arg.startsWith('--out='))?.slice(6) || 'output/detail-feedback-20261117/source');
const resourceDir = process.argv.find(arg => arg.startsWith('--resource-dir='))?.slice(15);
const selectedEngine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9);
const selectedCase = process.argv.find(arg => arg.startsWith('--case='))?.slice(7);
const sessions = ['chatgpt-feedback', 'chatgpt-other'].map((id, i) => ({ id, platform: 'chatgpt',
  title: ['慢加载会话', '另一个会话'][i], workspace: 'C:/fixture', messageCount: 2,
  messages: [{ id: id + '-q', role: 'user', body: '历史提问 ' + i, ts: 1 },
    { id: id + '-a', role: 'assistant', body: '完整历史回复 ' + i, ts: 2 }] }));
let files, browser, activePage, mode = 'hold', preview = true, empty = false, sends = 0, stamp = Date.now();
const pending = new Set(), streams = new Set(), sockets = new Set(), errors = [], cases = [], hashes = {};
const frame = id => ({ ts: ++stamp, sessions: sessions.map(({ messages, ...meta }) => ({ ...meta,
    messageCount: empty && meta.id === sessions[0].id ? 0 : messages.length,
    ...(preview && !empty ? { lastMessage: messages.at(-1) } : {}) })),
  activeSession: id ? { ...sessions.find(s => s.id === id), messages: empty && id === sessions[0].id ? [] : sessions.find(s => s.id === id).messages } : null,
  viewSessionId: id || null, bridgeConnected: true, chatgptPortUp: true, composerLive: {},
  waitSnapshot: { pendingWaits: [], sessionQueueCounts: {}, sessionRuntimeStatuses: {} } });
const json = (res, value) => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
const broadcast = id => { const data = 'event: state\ndata: ' + JSON.stringify(frame(id)) + '\n\n'; for (const res of streams) res.write(data); };
const release = () => { for (const { res, body } of pending) if (!res.destroyed) json(res, body); pending.clear(); };
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://fixture'); let raw = '';
  for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  if (url.pathname === '/api/connection') return json(res, { ok: true, workspaceId: 'feedback-fixture', generation: 1, capabilities: ['workspace-guard-v1'] });
  if (url.pathname === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' }); streams.add(res);
    res.on('close', () => streams.delete(res)); return res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
  }
  if (url.pathname === '/api/view' && !body.includeFrame) return json(res, { ok: true });
  if (url.pathname === '/api/view' || url.pathname === '/api/state') {
    const post = url.pathname === '/api/view', id = post ? body.sessionId : url.searchParams.get('view');
    if (mode === 'fail' && id === sessions[0].id) { res.statusCode = 503; return json(res, { ok: false }); }
    const value = post ? { ok: true, frame: frame(id) } : frame(id);
    if (id === sessions[0].id && mode === 'hold') {
      const entry = { res, body: value }; pending.add(entry); res.on('close', () => pending.delete(entry)); return;
    }
    return json(res, value);
  }
  if (['/api/reply', '/api/compose'].includes(url.pathname)) sends++;
  if (url.pathname.startsWith('/api/')) return json(res, { ok: true, models: [], steps: [], order: [], commands: [] });
  const name = url.pathname === '/' ? '/index.html' : url.pathname, resource = files.get(name);
  if (!resource) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', name.endsWith('.js') ? 'text/javascript' : name.endsWith('.css') ? 'text/css' : name.endsWith('.woff2') ? 'font/woff2' : 'text/html');
  res.end(resource);
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  fs.mkdirSync(out, { recursive: true });
  const { phoneSourceFiles } = await import('../relay/phone-shell.mjs');
  files = new Map([...phoneSourceFiles()].map(([route, source]) => {
    const override = resourceDir && path.join(resourceDir, route.slice(1));
    return [route, fs.readFileSync(override && fs.existsSync(override) ? override : source)];
  }));
  for (const name of ['/app.js', '/app.css', '/index.html']) hashes[name] = crypto.createHash('sha256').update(files.get(name)).digest('hex');
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  for (const engine of selectedEngine ? [selectedEngine] : ['chromium', 'webkit']) {
    const webkit = engine === 'webkit';
    browser = webkit
      ? await require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({ headless: true })
      : await require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core')).launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    for (const name of selectedCase ? [selectedCase] : ['cold', 'preview', 'cached', 'cached-current', 'empty', 'retry', 'sse', 'switch']) {
      mode = name.startsWith('cached') ? 'instant' : 'hold'; preview = name !== 'cold'; empty = name === 'empty';
      const context = webkit ? await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' }) : await browser.createBrowserContext();
      const page = await context.newPage(); activePage = page; page.setDefaultTimeout(8000);
      page.on('pageerror', error => errors.push({ engine, name, message: error.message }));
      const init = () => localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'direct', 'feedback-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt');
      if (webkit) await page.addInitScript(init);
      else { await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true }); await page.evaluateOnNewDocument(init); }
      const wait = (fn, arg) => webkit ? page.waitForFunction(fn, arg) : page.waitForFunction(fn, {}, arg);
      const tap = selector => page.$eval(selector, node => node.click());
      const open = () => tap('.session-item[data-session-id="chatgpt-feedback"]');
      const back = async () => { await tap('#back-btn'); await wait(() => !document.getElementById('list-screen').hidden && !history.state?.view); };
      const loaded = () => wait(isEmpty => document.getElementById('chat-loading').hidden && document.getElementById('messages').getAttribute('aria-busy') === 'false' && (isEmpty || document.querySelector('#messages [data-msg-id="chatgpt-feedback-q"]')), empty);
      const feedback = () => page.evaluate(() => {
        const load = document.getElementById('chat-loading'), status = load.querySelector('.chat-load-status'), spinner = load.querySelector('.chat-load-spinner');
        const r = status?.getBoundingClientRect(), animation = spinner?.getAnimations()[0];
        return { visible: !load.hidden && !!r?.width && !!r?.height && getComputedStyle(status).visibility === 'visible',
          cover: load.classList.contains('is-cover'), label: status?.textContent.trim(), busy: document.getElementById('messages').getAttribute('aria-busy'),
          spinning: !!animation && animation.playState === 'running', overflow: document.documentElement.scrollWidth > innerWidth,
          overlapsMessages: !!r && r.bottom > document.getElementById('messages').getBoundingClientRect().top,
          header: getComputedStyle(document.querySelector('#chat-screen .net-spin')).display, flight: document.getElementById('flight-overlay').hidden,
          messages: document.querySelectorAll('#messages .msg').length };
      });
      await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item[data-session-id="chatgpt-feedback"]');
      if (name.startsWith('cached')) {
        await open(); await loaded(); await back(); mode = 'hold';
        if (name === 'cached') {
          broadcast(null);
          await tap('.session-item[data-session-id="chatgpt-other"]');
          await page.waitForSelector('#messages [data-msg-id="chatgpt-other-q"]'); await back();
        }
      }
      await open();
      await wait(() => document.getElementById('chat-screen').hidden === false);
      await pause(100);
      const state = await feedback();
      assert.equal(state.visible, true, name + ': pending detail must have visible feedback, including previews and complete caches');
      assert.equal(state.busy, 'true'); assert.equal(state.spinning, true); assert.equal(state.overflow, false);
      assert.equal(state.cover, name === 'cold' || name === 'empty'); assert.equal(state.header, 'none'); assert.equal(state.flight, true);
      if (!state.cover) assert.equal(state.overlapsMessages, false, 'Status must not cover readable history');
      if (name === 'preview' || name.startsWith('cached')) assert.ok(state.messages > 0, 'Existing content remains readable');
      if (name === 'preview' || name === 'cold') {
        for (const width of [320, 390, 430]) {
          if (webkit) await page.setViewportSize({ width, height: 844 }); else await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true });
          assert.equal((await feedback()).overflow, false);
          await page.screenshot({ path: path.join(out, engine + '-' + name + '-' + width + '.png') });
        }
        // A list heartbeat must not dismiss the indicator or restart its animation.
        const before = await page.evaluate(() => {
          const animation = document.querySelector('.chat-load-spinner').getAnimations()[0];
          window.__detailFeedbackAnimation = animation; animation.playbackRate = .1;
          return Number(animation.currentTime);
        });
        broadcast(null); await pause(1500);
        assert.equal((await feedback()).visible, true, 'Feedback stays present throughout a slow read');
        const motion = await page.evaluate(() => {
          const animation = document.querySelector('.chat-load-spinner').getAnimations()[0];
          const result = { same: animation === window.__detailFeedbackAnimation, time: Number(animation.currentTime) };
          animation.playbackRate = 1; return result;
        });
        assert.equal(motion.same, true, 'Heartbeats preserve the running animation'); assert.ok(motion.time > before, 'Animation advances at 10% playback speed');
        if (webkit) await page.emulateMedia({ reducedMotion: 'reduce' }); else await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
        const reduced = await feedback(); assert.equal(reduced.visible, true); assert.ok(reduced.label.includes('正在加载会话'));
        assert.equal(reduced.spinning, false, 'Reduced motion retains the visible static status');
        if (webkit) await page.emulateMedia({ reducedMotion: 'no-preference' }); else await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
      }
      if (name === 'retry') {
        for (const { res } of [...pending]) { res.statusCode = 503; json(res, { ok: false }); } mode = 'fail';
        await page.waitForSelector('#chat-load-error:not([hidden])');
        assert.equal(await page.$eval('#chat-loading', node => node.hidden), true);
        assert.ok(await page.$('#messages .msg'), 'Failure preserves the preview');
        mode = 'hold'; await tap('#chat-load-retry'); await pause(100); assert.equal((await feedback()).visible, true);
      } else if (name === 'sse') {
        broadcast(sessions[0].id); await loaded(); assert.ok(pending.size > 0, 'SSE can settle the view before HTTP completes');
      } else if (name === 'switch') {
        await back(); await tap('.session-item[data-session-id="chatgpt-other"]');
        await page.waitForSelector('#messages [data-msg-id="chatgpt-other-q"]'); release(); await pause(200);
        assert.equal(await page.$eval('#chat-title', node => node.textContent), '另一个会话');
        assert.equal(await page.$eval('#chat-loading', node => node.hidden), true);
      }
      if (name !== 'switch') { release(); await loaded(); }
      cases.push({ engine, name, state, ok: true }); console.log(JSON.stringify({ engine, name, ok: true }));
      await context.close(); activePage = null;
    }
    await browser.close(); browser = null;
  }
  assert.equal(sends, 0); assert.deepEqual(errors, []);
})().catch(async error => {
  console.error(error.stack); process.exitCode = 1;
  if (activePage) await activePage.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
}).finally(async () => {
  if (browser) await browser.close(); for (const socket of sockets) socket.destroy();
  if (server.listening) await new Promise(resolve => server.close(resolve));
  fs.writeFileSync(path.join(out, 'result.json'), JSON.stringify({ ok: !process.exitCode, hashes, cases, errors, sends }, null, 2));
});
