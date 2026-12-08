// Real phone resources, isolated HTTP/SSE, no native window or model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const out = path.resolve(process.argv.find(arg => arg.startsWith('--out='))?.slice(6) || 'output/session-load-20261116/source');
const appFile = process.argv.find(arg => arg.startsWith('--app-file='))?.slice(11);
const resourceDir = process.argv.find(arg => arg.startsWith('--resource-dir='))?.slice(15);
const selectedCase = process.argv.find(arg => arg.startsWith('--case='))?.slice(7);
const selectedEngine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9);
const sid = 'chatgpt-slow-history', other = 'chatgpt-load-other';
const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/l9sAAAAASUVORK5CYII=', 'base64');
const image = Buffer.concat([png, Buffer.alloc(1500000)]).toString('base64');
const messages = [
  { id: 'pictured-question', role: 'user', body: '带图的历史提问\n![附件](data:image/png;base64,' + image + ')', ts: 1700000000000 },
  { id: 'loaded-answer', role: 'assistant', body: '完整记录已经加载。\n这条回复必须出现在提问后面。', ts: 1700000000001 },
];
let files, resources, browser, activePage, scenario = '', views = 0, fallbackReads = 0, sends = 0, retriesReady = false;
const hashes = {};
const streams = new Set(), timers = new Set(), calls = [], errors = [], cases = [], cancelledReads = [];
const later = (callback, ms) => { const timer = setTimeout(() => { timers.delete(timer); callback(); }, ms); timers.add(timer); return timer; };
const frame = id => {
  const sessions = [
    { id: sid, title: '带图会话加载', platform: 'chatgpt', messageCount: messages.length },
    { id: other, title: '另一个会话', platform: 'chatgpt', messageCount: 1 },
  ];
  return { ts: Date.now(), sessions, viewSessionId: id || null,
    activeSession: id ? { ...sessions.find(row => row.id === id), messages: id === sid ? messages : [{ id: 'other-answer', role: 'assistant', body: '另一个会话', ts: 1700000000002 }] } : null,
    waitSnapshot: { sessionRuntimeStatuses: {}, sessionQueueCounts: {}, pendingWaits: [] },
    busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, composerLive: {}, outbox: [], outboxCounts: {}, bridgeConnected: true };
};
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, 'http://fixture'); let raw = '';
    for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : {};
    const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
    if (url.pathname === '/api/connection') return json({ ok: true, userId: 'fixture-user', workspaceId: 'load-fixture', generation: 1, capabilities: ['workspace-guard-v1'] });
    if (url.pathname === '/api/events') {
      res.writeHead(200, { 'content-type': 'text/event-stream' }); streams.add(res);
      res.on('close', () => streams.delete(res)); return res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n');
    }
    if (url.pathname === '/api/view' || url.pathname === '/api/state') {
      const id = url.pathname === '/api/view' ? body.sessionId : url.searchParams.get('view');
      if (!id) return json(url.pathname === '/api/view' ? { ok: true } : frame(null));
      if (url.pathname === '/api/view') views++; else fallbackReads++;
      calls.push({ scenario, path: url.pathname, id });
      const requestCase = scenario;
      res.on('close', () => { if (!res.writableEnded) cancelledReads.push({ scenario: requestCase, path: url.pathname, id }); });
      const value = url.pathname === '/api/view' ? { ok: true, frame: frame(id) } : frame(id);
      if (id !== sid) return json(value);
      if (scenario === 'fallback' && url.pathname === '/api/view') { res.writeHead(404, { 'content-type': 'application/json' }); return res.end('{"ok":false,"error":"client not connected"}'); }
      if (scenario === 'retry' && !retriesReady) { res.writeHead(502, { 'content-type': 'application/json' }); return res.end('{"ok":false,"error":"temporary failure"}'); }
      if (scenario === 'slow-headers') { later(() => { if (!res.destroyed) json(value); }, 9200); return; }
      if (scenario === 'total-limit') {
        res.writeHead(200, { 'content-type': 'application/json' }); res.write('{');
        const pump = () => { if (!res.destroyed) { res.write(' '); later(pump, 100); } }; later(pump, 100); return;
      }
      if (scenario === 'slow-body' || scenario === 'switch' || scenario === 'stalled-body') {
        const text = JSON.stringify(value); res.writeHead(200, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(text) });
        res.write(text.slice(0, 256));
        if (scenario === 'stalled-body') return;
        let offset = 256;
        const pump = () => {
          if (res.destroyed) return;
          const end = Math.min(offset + 200000, text.length); res.write(text.slice(offset, end)); offset = end;
          if (offset === text.length) res.end(); else later(pump, 1000);
        };
        later(pump, 1000); return;
      }
      return json(value);
    }
    if (url.pathname === '/api/reply' || url.pathname === '/api/compose') sends++;
    if (url.pathname === '/api/session-model') return json({ ok: true, engine: 'chatgpt', models: [], params: [] });
    if (url.pathname.startsWith('/api/')) return json({ ok: true, steps: [], commands: [], clients: [] });
    const file = files.get(url.pathname === '/' ? '/index.html' : url.pathname);
    if (!file) { res.writeHead(404); return res.end(); }
    res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.woff2') ? 'font/woff2' : file.endsWith('.png') ? 'image/png' : 'text/html');
    res.end(resources.get(url.pathname === '/' ? '/index.html' : url.pathname));
  } catch (error) { if (!res.destroyed) { res.writeHead(500); res.end(JSON.stringify({ error: error.message })); } }
});
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  fs.mkdirSync(out, { recursive: true });
  files = (await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href)).phoneSourceFiles();
  if (resourceDir) for (const [route] of files) {
    const candidate = path.resolve(resourceDir, route.slice(1)); if (fs.existsSync(candidate)) files.set(route, candidate);
  }
  if (appFile) files.set('/app.js', path.resolve(appFile));
  resources = new Map([...files].map(([route, file]) => [route, fs.readFileSync(file)]));
  for (const route of ['/app.js', '/accounts.js', '/index.html']) hashes[route] = crypto.createHash('sha256').update(resources.get(route)).digest('hex');
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const engines = selectedEngine ? [selectedEngine] : ['chromium', 'webkit'];
  for (const engine of engines) {
    if (engine === 'webkit') {
      const { webkit } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');
      browser = await webkit.launch({ headless: true });
    } else browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    for (const name of selectedCase ? [selectedCase] : ['slow-body', 'slow-headers', 'stalled-body', 'total-limit', 'fallback', 'retry', 'switch']) {
      scenario = name; views = 0; fallbackReads = 0; retriesReady = false;
      const context = engine === 'webkit' ? await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' }) : await browser.createBrowserContext();
      const page = await context.newPage(); activePage = page; page.setDefaultTimeout(22000);
      page.on('pageerror', error => errors.push({ engine, scenario: name, message: error.message }));
      const init = caseName => {
        localStorage.setItem('linger.partition.' + JSON.stringify([location.origin, 'fixture-user', 'load-fixture']) + '.linger.mobile.clientEngine.v1', 'chatgpt');
        window.__loadTrace = { errorsShown: 0 };
        new MutationObserver(() => { if (document.getElementById('chat-load-error')?.hidden === false) window.__loadTrace.errorsShown++; }).observe(document, { subtree: true, attributes: true, attributeFilter: ['hidden'] });
        if (caseName === 'total-limit') {
          // Keep real network/body progress; only accelerate the absolute cap.
          const timeout = window.setTimeout.bind(window);
          window.setTimeout = (callback, ms, ...args) => timeout(callback, ms === 120000 ? 1600 : ms, ...args);
        }
      };
      if (engine === 'webkit') await page.addInitScript(init, name);
      else { await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true }); await page.evaluateOnNewDocument(init, name); }
      const tap = selector => page.$eval(selector, node => node.click());
      await page.goto('http://127.0.0.1:' + server.address().port + '/#k=fixture', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('.session-item[data-session-id="' + sid + '"]');
      const started = Date.now(); await tap('.session-item[data-session-id="' + sid + '"]');
      if (name === 'switch') {
        await pause(300); await tap('#back-btn'); await tap('.session-item[data-session-id="' + other + '"]');
        await page.waitForSelector('#messages [data-msg-id="other-answer"]'); await pause(1200);
        assert.equal(await page.$eval('#chat-load-error', node => node.hidden), true);
        assert.deepEqual(await page.$$eval('#messages > .msg', nodes => nodes.map(node => node.dataset.msgId)), ['other-answer']);
        assert.ok(cancelledReads.some(row => row.scenario === name && row.id === sid), 'Leaving the chat aborts its body download');
      } else if (name === 'stalled-body' || name === 'total-limit') {
        await page.waitForSelector('#chat-load-error:not([hidden])', { timeout: name === 'total-limit' ? 6500 : 38000 });
        assert.equal(await page.$eval('#chat-loading', node => node.hidden), true, 'A stalled body settles with a retry action');
        assert.equal(fallbackReads, 1, 'Stalled POST gets one bounded fallback');
      } else {
        if (name === 'retry') { await page.waitForSelector('#chat-load-error:not([hidden])'); retriesReady = true; await tap('#chat-load-retry'); }
        await page.waitForSelector('#messages [data-msg-id="loaded-answer"]');
        assert.equal(await page.$eval('#chat-load-error', node => node.hidden), true, 'Healthy history never ends on the load error');
        assert.equal(await page.$eval('#chat-loading', node => node.hidden), true);
        assert.deepEqual(await page.$$eval('#messages > .msg', nodes => nodes.map(node => node.dataset.msgId)), ['pictured-question', 'loaded-answer']);
        assert.equal(await page.$eval('#messages img', node => node.src.length), 'data:image/png;base64,'.length + image.length, 'Inline image is intact');
        if (name.startsWith('slow-')) {
          assert.equal(fallbackReads, 0, 'A progressing transcript is not downloaded twice');
          assert.equal(await page.evaluate(() => window.__loadTrace.errorsShown), 0, 'No false error is flashed');
        }
      }
      const result = { engine, scenario: name, ms: Date.now() - started, views, fallbackReads, ok: true }; cases.push(result); console.log(JSON.stringify(result));
      await page.screenshot({ path: path.join(out, engine + '-' + name + '.png') }); await context.close(); activePage = null;
      for (const timer of timers) clearTimeout(timer); timers.clear();
    }
    await browser.close(); browser = null;
  }
  assert.equal(sends, 0); assert.deepEqual(errors, []);
})().catch(async error => {
  console.error(error.stack); process.exitCode = 1;
  if (activePage) await activePage.screenshot({ path: path.join(out, 'failure.png') }).catch(() => {});
}).finally(async () => {
  for (const timer of timers) clearTimeout(timer); timers.clear();
  if (browser) await browser.close(); for (const stream of streams) stream.end(); server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
  fs.writeFileSync(path.join(out, 'result.json'), JSON.stringify({ ok: !process.exitCode, appFile: appFile || 'source', resourceDir, hashes, cases, errors, sends, calls, cancelledReads }, null, 2));
});
