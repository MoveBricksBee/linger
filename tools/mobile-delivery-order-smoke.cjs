// Private HTTP/IndexedDB phone fixtures; no desktop sessions or model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const { pathToFileURL } = require('node:url');
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE ||
  (process.platform === 'win32' ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright'));
const edge = process.env.CHROME_PATH || 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const sid = 'chatgpt-delivery-order';
const image = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/lWQAAAAASUVORK5CYII=', 'base64');
const caption = '这样对不对';
const output = process.env.LINGER_TEST_OUTPUT || path.resolve(__dirname, '../output/mobile-delivery-order-20261116');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  if (process.env.LINGER_MOBILE_APP) shell.resources.get('/app.js').bytes = fs.readFileSync(process.env.LINGER_MOBILE_APP);
  if (process.env.LINGER_INTERACTIONS) shell.resources.get('/format-assets/linger-interactions.js').bytes = fs.readFileSync(process.env.LINGER_INTERACTIONS);
  fs.mkdirSync(output, { recursive: true });
  const streams = new Set(), posts = [], polls = [], serverErrors = [], reports = [];
  let messages, mode, accepted, view;
  const frame = selected => {
    const session = { id: sid, title: '喂奶夜间闹钟 · 发送回归', platform: 'chatgpt', workspace: 'C:/fixture', messageCount: messages.length, lastTs: messages.at(-1).ts };
    return { sessions: [session], viewSessionId: selected || null, activeSession: selected ? { ...session, messages } : null,
      waitSnapshot: { sessionRuntimeStatuses: { [sid]: { status: 'waitingUser', since: 1 } }, sessionFronts: { [sid]: { front: { requestId: 'wait-ready', text: 'ready', since: 1 } } } },
      composerLive: {}, outbox: [], outboxCounts: {}, busyAuto: { sessions: {}, pending: [] }, ts: Date.now() };
  };
  const emit = () => { for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(frame(view)) + '\n\n'); };
  const server = http.createServer(async (req, res) => {
    try {
      const u = new URL(req.url, 'http://fixture');
      const json = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(body)); };
      if (u.pathname === '/_account/me') return json(200, { ok: true, kind: 'phone', userId: 'delivery-order-user', email: 'fixture@example.com' });
      if (u.pathname === '/api/connection') return json(200, { ok: true, userId: 'delivery-order-user', workspaceId: 'delivery-order-workspace', generation: 1, capabilities: ['workspace-guard-v1'] });
      if (u.pathname === '/api/events') {
        res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res));
        return res.write('event: state\ndata: ' + JSON.stringify(frame(view)) + '\n\n');
      }
      if (u.pathname === '/api/state') return json(200, frame(u.searchParams.get('view')));
      let raw = ''; if (req.method === 'POST') for await (const chunk of req) raw += chunk;
      const body = raw ? JSON.parse(raw) : {};
      if (u.pathname === '/api/view') { view = body.sessionId; return json(200, { ok: true, frame: frame(view) }); }
      if (u.pathname === '/api/reply') {
        assert.equal(body.sessionId, sid); assert.ok(body.requestId); posts.push(body);
        if (mode === 'unknown') {
          assert.equal(body.images[0].data, image.toString('base64'));
          // A reply frame can precede the user echo while the write is settling.
          messages.push({ id: 'answer', role: 'assistant', body: '已检查截图，删除对象选查找结果。', ts: Date.now() });
        } else {
          messages.push({ id: 'gateway-user', role: 'user', body: body.text, ts: Date.now() },
            { id: 'gateway-answer', role: 'assistant', body: '这条提问也已受理。', ts: Date.now() + 1 });
        }
        json(202, { ok: true, pending: true, requestId: body.requestId }); emit(); return;
      }
      if (u.pathname === '/api/reply-status') {
        const id = u.searchParams.get('requestId'); polls.push(id);
        if (mode === 'unknown' && polls.filter(value => value === id).length === 2) return json(503, { error: 'fixture desktop reconnecting' });
        if (mode === 'gateway' && polls.filter(value => value === id).length === 1) return json(502, { error: 'fixture temporary gateway failure' });
        return accepted || mode === 'gateway'
          ? json(200, { ok: true, accepted: true, requestId: id })
          : json(200, { ok: false, deliveryUnknown: true, requestId: id });
      }
      if (u.pathname.startsWith('/api/')) return json(200, { ok: true, models: [], clients: [], commands: [] });
      const asset = shell.resources.get(u.pathname === '/phone/' ? '/index.html' : u.pathname);
      if (!asset) return json(404, { error: 'not_found' });
      res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
    } catch (error) { serverErrors.push(error.stack); if (!res.headersSent) res.writeHead(500); res.end('fixture failed'); }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    for (const [engine, type, device] of [['android-chromium', chromium, 'Pixel 5'], ['iphone-webkit', webkit, 'iPhone 13']]) {
      messages = [{ id: 'ready', role: 'assistant', body: '上一轮回答', ts: 1 }];
      mode = 'unknown'; accepted = false; view = null; posts.length = 0; polls.length = 0;
      const browser = await type.launch({ headless: true, ...(type === chromium && process.platform === 'win32' ? { executablePath: edge } : {}) });
      try {
        const context = await browser.newContext({ ...devices[device], serviceWorkers: 'block' });
        await context.addInitScript(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
        const page = await context.newPage(), errors = [], checks = [];
        page.on('pageerror', error => errors.push(error.message)); page.setDefaultTimeout(15000);
        await page.goto('http://127.0.0.1:' + server.address().port + '/phone/#s=delivery-order-fixture', { waitUntil: 'domcontentloaded' });
        await page.locator('.session-item[data-session-id="' + sid + '"]').tap();
        await page.locator('#messages [data-msg-id="ready"]').waitFor();

        // Switching surfaces must not leave a second persistent exclamation.
        await page.evaluate(() => {
          lingerInteractions.notify('之前的连接提示', 'warning', { surface: document.body });
          lingerInteractions.notify('当前操作提示', 'warning', { surface: document.querySelector('.chat-composer'), target: document.querySelector('#send-btn') });
        });
        assert.equal(await page.locator('.linger-notice').count(), 1);
        assert.equal(await page.locator('#send-btn .linger-feedback-mark').count(), 0);
        assert.match(await page.locator('.linger-notice-message').textContent(), /当前操作提示/);
        await page.locator('.linger-notice-close').tap();
        await page.locator('.linger-notice').waitFor({state:'detached'});
        checks.push('one automatic warning across surfaces; send remains uncovered');

        await page.locator('#input').fill(caption);
        await page.locator('#attach-input').setInputFiles({ name: 'phone-original.png', mimeType: 'image/png', buffer: image });
        await page.waitForFunction(() => document.querySelectorAll('#attach-strip img').length === 1);
        await page.locator('#send-btn').tap();
        await page.locator('#messages [data-msg-id="answer"]').waitFor();
        await page.locator('.msg-delivery[data-state="sending"]').waitFor();
        const assertPendingOrder = async () => {
          const order = await page.locator('#messages > .msg').evaluateAll(nodes => nodes.map(n => ({ id: n.dataset.msgId, pending: n.classList.contains('msg-pending') })));
          assert.equal(order.filter(row => row.pending).length, 1);
          assert.ok(order.findIndex(row => row.pending) < order.findIndex(row => row.id === 'answer'), JSON.stringify(order));
          assert.equal(order[0].id, 'ready');
        };
        await assertPendingOrder();
        for (let i = 0; i < 3; i++) { emit(); await sleep(80); await assertPendingOrder(); }
        assert.equal(await page.locator('details.linger-feedback-signal').count(), 0, 'Inline delivery recovery owns uncertainty feedback');
        await sleep(5100);
        assert.equal(posts.length, 1); assert.equal(await page.locator('.msg-delivery[data-state="sending"]').count(), 1);
        assert.ok(polls.length >= 2, 'Unknown delivery is rechecked without another submit');
        assert.equal(await page.locator('details.linger-feedback-signal').count(), 0, 'A background 503 does not recreate a floating warning');
        assert.ok(polls.every(id => id === posts[0].requestId));
        checks.push('reply-before-user frame keeps the question first; unknown remains honest; no duplicate POST');
        await page.screenshot({ path: path.join(output, engine + '-uncertain.png') });

        // A late ACK clears itself. Metadata-only attachment changes must not
        // leave a second local copy below the now-authoritative answer.
        const body = '![stored-name.png](data:image/png;base64,' + image.toString('base64') + ')\r\n\r\n' + caption;
        messages.splice(1, 0, { id: 'confirmed-user', role: 'user', body, ts: Date.now() - 1000 });
        accepted = true; emit();
        await page.waitForFunction(() => document.querySelectorAll('#messages > .msg-user').length === 1 && !document.querySelector('#messages .msg-pending'));
        await page.locator('[data-msg-id="confirmed-user"] .msg-delivery[data-state="accepted"]').waitFor({ timeout: 18000 });
        assert.equal(posts.length, 1);
        assert.deepEqual(await page.locator('#messages > .msg').evaluateAll(nodes => nodes.map(n => n.dataset.msgId)), ['ready', 'confirmed-user', 'answer']);
        checks.push('late acceptance clears automatically; complete image and caption adopt one authoritative user bubble');

        mode = 'gateway'; accepted = false;
        await page.locator('#input').fill('核对完成后的下一条提问'); await page.locator('#send-btn').tap();
        await page.waitForFunction(() => document.getElementById('send-btn').getAttribute('aria-busy') !== 'true' && !document.querySelector('.msg-pending'), { timeout: 15000 });
        assert.equal(posts.length, 2);
        assert.equal(polls.filter(id => id === posts[1].requestId).length, 2);
        assert.equal(await page.locator('[data-msg-id="gateway-user"] .msg-delivery[data-state="accepted"]').count(), 1);
        assert.equal(await page.locator('details.linger-feedback-signal').count(), 0);
        checks.push('temporary receipt 502 recovers with the same request ID; next question accepted once');

        for (const width of [320, 390, 430]) {
          await page.setViewportSize({ width, height: 844 });
          await page.evaluate(width => { document.documentElement.dataset.theme = width === 390 ? 'light' : 'dark'; }, width);
          const bounds = await page.locator('#send-btn').boundingBox();
          assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= width + 1 && bounds.y + bounds.height <= 845);
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          await page.screenshot({ path: path.join(output, engine + '-' + width + '.png') });
        }
        assert.deepEqual(errors, []); assert.deepEqual(serverErrors, []);
        reports.push({ engine, checks, widths: [320, 390, 430], posts: posts.length, errors });
      } finally { await browser.close(); }
    }
    fs.writeFileSync(path.join(output, 'result.json'), JSON.stringify({ ok: true, reports }, null, 2));
    console.log(JSON.stringify({ ok: true, reports, output }));
  } finally {
    for (const stream of streams) stream.destroy();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
