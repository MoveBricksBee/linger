'use strict';
// Exercise real phone UI over HTTP with interrupted, missing and stalled history.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
let resources;
const sessions = ['chatgpt-one', 'chatgpt-two'].map((id, i) => ({ id, platform: 'chatgpt',
  title: 'Detail ' + i, workspace: 'C:/test', workspaceSource: 'authoritative', messageCount: 2,
  messages: [{ id: id + '-1', role: 'user', body: 'Question ' + i, ts: 1 },
    { id: id + '-2', role: 'assistant', body: 'Saved answer ' + i, ts: 2 }] }));
const frame = view => ({ sessions: sessions.map(({ messages, ...meta }) => meta),
  activeSession: sessions.find(s => s.id === view) || null, viewSessionId: view || null,
  waitSnapshot: { pendingWaits: [], sessionQueueCounts: {}, sessionRuntimeStatuses: {} },
  bridgeConnected: true, chatgptPortUp: true, composerLive: {}, ts: Date.now() });
let mode = 'ok';
let backgroundModels = 0, backgroundMirrors = 0;
const streams = new Set(), sockets = new Set(), log = [];
const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, 'http://localhost');
  let raw = '';
  for await (const chunk of req) raw += chunk;
  const body = raw ? JSON.parse(raw) : {};
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  if (url.pathname === '/api/connection') return json({ ok: true, workspaceId: 'detail-fixture',
    generation: 1, capabilities: ['workspace-guard-v1'] });
  if (url.pathname === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res);
    res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
    res.on('close', () => streams.delete(res));
    return;
  }
  if (mode === 'background' && url.pathname === '/api/session-model') {
    backgroundModels++;
    return setTimeout(() => json({ ok: true, engine: 'chatgpt', model: 'fixture-model', pending: true, models: [] }), 250);
  }
  if (mode === 'background' && url.pathname === '/api/mirror/subscribe') {
    backgroundMirrors++;
    return setTimeout(() => json({ ok: false, error: 'mirror temporarily unavailable' }), 250);
  }
  if (url.pathname === '/api/header-feedback-check') return setTimeout(() => json({ ok: true }), 300);
  if (url.pathname === '/api/view' && !body.includeFrame) return json({ ok: true });
  if (url.pathname === '/api/view' || url.pathname === '/api/state') {
    const post = url.pathname === '/api/view', view = post ? body.sessionId : url.searchParams.get('view');
    log.push({ post, view, mode });
    if (mode === 'fail' || (post && mode === 'disconnected')) {
      res.statusCode = post ? 404 : 503;
      return json({ ok: false, error: 'client not connected' });
    }
    if (mode === 'missing') return json(post ? { ok: true, frame: frame(null) } : frame(null));
    if (post && (mode === 'hang' || mode === 'stalled-body')) {
      if (mode === 'stalled-body') { res.writeHead(200, { 'content-type': 'application/json' }); res.write('{"ok":'); }
      return;
    }
    const data = post ? { ok: true, frame: frame(view) } : frame(view);
    if (mode === 'late' && view === 'chatgpt-one') return setTimeout(() => json(data), 600);
    return json(data);
  }
  if (url.pathname.startsWith('/api/')) return json({ ok: true, models: [], steps: [], order: [] });
  const name = url.pathname === '/' ? 'index.html' : url.pathname.slice(1);
  const file = resources.get('/' + name);
  if (!file || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', name.endsWith('.js') ? 'text/javascript' : name.endsWith('.css') ? 'text/css' : 'text/html');
  res.end(fs.readFileSync(file));
});
server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });

(async () => {
  const { phoneSourceFiles } = await import('../relay/phone-shell.mjs');
  resources = phoneSourceFiles();
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: true, args: ['--no-first-run', '--disable-gpu'] });
  try {
    const errors = [];
    let page, context;
    const origin = 'http://127.0.0.1:' + server.address().port;
    const reset = async next => {
      if (context) await context.close();
      // Faults deliberately leave responses open. Isolate each scenario's HTTP
      // connection pool rather than carrying those broken sockets into the next.
      context = await browser.createBrowserContext();
      page = await context.newPage();
      page.on('pageerror', e => errors.push(e.message));
      page.setDefaultTimeout(12000);
      await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: false });
      await page.evaluateOnNewDocument(() => {
        const scope = JSON.stringify([location.origin, 'direct', 'detail-fixture']);
        localStorage.setItem('linger.partition.' + scope + '.linger.mobile.clientEngine.v1', 'chatgpt');
      });
      mode = next;
      await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item[data-session-id="chatgpt-one"]').catch(async error => {
        console.error(JSON.stringify({ mode, errors, text: (await page.$eval('body', el => el.innerText)).slice(-2000) }));
        throw error;
      });
    };
    const open = id => page.$eval('.session-item[data-session-id="' + id + '"]', el => el.click());
    const answer = text => page.waitForFunction(value => document.getElementById('messages').textContent.includes(value)
      && document.getElementById('chat-loading').hidden, {}, text);
    const back = async () => {
      await page.$eval('#back-btn', el => el.click());
      await page.waitForSelector('#list-screen:not([hidden])');
      await page.waitForFunction(() => !(history.state && history.state.view));
    };
    if (!process.argv.includes('--only-late')) {
    await reset('background');
    await open('chatgpt-one');
    await answer('Saved answer 0');
    assert.equal(await page.$eval('#chat-screen .net-spin', el => getComputedStyle(el).display), 'none', 'Automatic model and mirror requests do not keep a loaded header spinning');
    await page.evaluate(() => {
      window.__headerBusyEvents = 0;
      new MutationObserver(() => {
        if (getComputedStyle(document.querySelector('#chat-screen .net-spin')).display !== 'none') window.__headerBusyEvents++;
      }).observe(document.getElementById('app'), { attributes: true, attributeFilter: ['class'] });
    });
    const backgroundDeadline = Date.now() + 7000;
    while ((backgroundModels < 2 || backgroundMirrors < 2) && Date.now() < backgroundDeadline) {
      await new Promise(resolve => setTimeout(resolve, 50));
    }
    assert.ok(backgroundModels >= 2 && backgroundMirrors >= 2, 'Real automatic model rechecks and mirror retries ran');
    assert.equal(await page.evaluate(() => window.__headerBusyEvents), 0, 'Repeated background requests never flash the header loader');
    await page.evaluate(() => { window.__feedbackDone = false; window.lingerMobileApi('/api/header-feedback-check').finally(() => { window.__feedbackDone = true; }); });
    assert.equal(await page.$eval('#chat-screen .net-spin', el => getComputedStyle(el).display), 'flex', 'Foreground requests retain header feedback');
    await page.waitForFunction(() => window.__feedbackDone);
    assert.equal(await page.$eval('#chat-screen .net-spin', el => getComputedStyle(el).display), 'none', 'Foreground completion clears the header loader');
    console.log('PASS: repeated background model/mirror reads stay quiet; foreground header feedback still starts and stops');

    await reset('disconnected');
    await open('chatgpt-one');
    await answer('Saved answer 0');
    assert.ok(log.some(r => !r.post && r.view === 'chatgpt-one'), '404 must recover through a direct history read');
    console.log('PASS: reconnecting SSE does not prevent HTTP history reads');

    for (const stalled of ['hang', 'stalled-body']) {
      await reset(stalled);
      // Headers allow the relay's 30s desktop wait. Body inactivity is bounded
      // separately so a progressing pictured transcript can finish downloading.
      page.setDefaultTimeout(stalled === 'hang' ? 40000 : 20000);
      const start = Date.now();
      await open('chatgpt-one');
      if (stalled === 'hang') {
        await page.waitForSelector('#chat-loading.is-cover:not([hidden])');
        for (const width of [320, 390, 430]) {
          await page.setViewport({ width, height: 844, isMobile: true, hasTouch: false });
          const loading = await page.evaluate(() => {
            const el = document.getElementById('chat-loading');
            return {
              skeleton: getComputedStyle(el.querySelector('.chat-load-skel')).display,
              header: getComputedStyle(document.querySelector('#chat-screen .net-spin')).display,
              connection: getComputedStyle(document.getElementById('conn-inline-chat')).display,
              extraLoader: !!el.querySelector('.motion-loader, .chat-load-ring'),
              accessibleStatus: el.querySelector('.sr-only')?.textContent,
              busy: document.getElementById('messages').getAttribute('aria-busy'),
              overflow: document.documentElement.scrollWidth > innerWidth,
            };
          });
          assert.deepEqual(loading, { skeleton: 'flex', header: 'none', connection: 'none', extraLoader: false,
            accessibleStatus: '正在加载会话', busy: 'true', overflow: false });
        }
        const out = path.resolve(__dirname, '../.linger-recon/mobile-detail-loading-20261103');
        fs.mkdirSync(out, { recursive: true });
        await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: false });
        await page.screenshot({ path: path.join(out, 'skeleton-only.png') });
        await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
        assert.equal(await page.$eval('.chat-load-skel .skel', el => getComputedStyle(el, '::after').opacity), '0');
        await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'no-preference' }]);
        console.log('PASS: in-thread skeleton and status at 320/390/430; no duplicate header/overlay loader; accessible status and reduced motion preserved');
      }
      await answer('Saved answer 0');
      assert.equal(await page.$eval('#messages', el => el.getAttribute('aria-busy')), 'false');
      assert.equal(await page.evaluate(() => {
        const app = document.getElementById('app'), wasBusy = app.classList.contains('is-net');
        app.classList.add('is-net');
        const display = getComputedStyle(document.querySelector('#chat-screen .net-spin')).display;
        app.classList.toggle('is-net', wasBusy);
        return display;
      }), 'flex', 'Other network actions retain header feedback after history loads');
      assert.ok(Date.now() - start < (stalled === 'hang' ? 38000 : 18000), 'Unresponsive headers and stalled bodies must both recover within their bounded wait');
      console.log('PASS: bounded recovery from ' + stalled);
    }
    await reset('fail');
    await open('chatgpt-one');
    await page.waitForSelector('#chat-load-error:not([hidden])');
    assert.equal(await page.$eval('#chat-loading', el => el.hidden), true);
    mode = 'ok';
    await page.$eval('#chat-load-retry', el => el.click());
    await answer('Saved answer 0');
    assert.equal(await page.$eval('#chat-load-error', el => el.hidden), true);
    await back();
    mode = 'fail';
    await open('chatgpt-one');
    await page.waitForSelector('#chat-load-error:not([hidden])');
    assert.match(await page.$eval('#messages', el => el.textContent), /Saved answer 0/, 'Failed refresh preserves cached history');
    console.log('PASS: visible failure, working retry, cached transcript preserved');

    await reset('fail');
    await open('chatgpt-one');
    await page.waitForSelector('#chat-load-error:not([hidden])');
    // SSE is healthy and keeps its original list-only view. No manual retry,
    // reload, online event or SSE reconnect is available to rescue this chat.
    await page.waitForFunction(()=>document.querySelector('#app').classList.contains('is-net')===false);
    mode = 'ok';
    const recoveredAt = Date.now();
    await answer('Saved answer 0');
    assert.equal(await page.$eval('#chat-load-error', el => el.hidden), true);
    assert.ok(Date.now() - recoveredAt < 6000, 'An open event stream must not block failed transcript recovery');
    console.log('PASS: failed history automatically recovers while the existing list-only SSE connection stays open');

    await reset('missing');
    await open('chatgpt-one');
    await page.waitForSelector('#chat-load-error:not([hidden])');
    console.log('PASS: a 200 response without a transcript is not treated as a successful empty chat');
    }

    await reset('late');
    const started = page.waitForRequest(r => new URL(r.url()).pathname === '/api/view'
      && r.postData()?.includes('chatgpt-one'));
    await open('chatgpt-one');
    await started;
    await back();
    await open('chatgpt-two');
    await answer('Saved answer 1').catch(async error => {
      console.error(JSON.stringify({ log: log.slice(-10), errors, ui: await page.evaluate(() => ({
        title: document.getElementById('chat-title').textContent,
        messages: document.getElementById('messages').textContent,
        error: !document.getElementById('chat-load-error').hidden,
        loading: !document.getElementById('chat-loading').hidden,
      })) }));
      throw error;
    });
    await new Promise(resolve => setTimeout(resolve, 800));
    assert.match(await page.$eval('#messages', el => el.textContent), /Saved answer 1/);
    assert.equal(await page.$eval('#chat-load-error', el => el.hidden), true);
    assert.deepEqual(errors, [], 'No uncaught page errors');
    console.log('PASS: cancelled old requests cannot overwrite a newly opened chat');
  } finally {
    await browser.close();
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; for (const socket of sockets) socket.destroy(); server.close(); });
