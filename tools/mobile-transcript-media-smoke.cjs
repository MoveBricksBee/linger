// Real phone assets, visible PNGs and competing list/detail frames. No model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http'), crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { chromium, webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE ||
  (process.platform === 'win32' ? 'D:/Python/Lib/site-packages/playwright/driver/package' : 'playwright'));
const sid = 'chatgpt-media', other = 'chatgpt-media-other';
const caption = '提问内容应一直显示，图片应能打开';
const png = fs.readFileSync(process.env.LINGER_TEST_IMAGE || path.resolve(__dirname, '../frontend/assets/linger-icon.png'));
const selectedEngine = process.argv.find(arg => arg.startsWith('--engine='))?.slice(9);
const selectedScenario = process.argv.find(arg => arg.startsWith('--scenario='))?.slice(11);
const began = Date.now();
const imageBody = '![附件.png](data:image/png;base64,' + png.toString('base64') + ')\n\n' + caption;
const out = path.resolve(process.env.LINGER_TEST_OUTPUT || path.join(__dirname, '../output/mobile-transcript-media-20261116'));
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(process.env.LINGER_PHONE_SHELL || path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  if (process.env.LINGER_MOBILE_APP) shell.resources.get('/app.js').bytes = fs.readFileSync(process.env.LINGER_MOBILE_APP);
  fs.mkdirSync(out, { recursive: true });
  const streams = new Set(), sockets = new Set(), held = new Set(), waitingImages = new Map(), errors = [], results = [];
  let mode = 'held', revision = 0, selected = null, empty = false, detailReads = 0, retryReads = 0;
  const originalMessage = { id: 'image-question', role: 'user', body: imageBody, ts: 1 };
  let message = originalMessage;
  const listTail = () => ({ ...message, body: mode === 'remote' || mode === 'opening' ? caption : '[图片]\n\n' + (mode === 'slow' ? '[图片]\n\n' : '') + caption,
    ...(mode === 'slow' ? { imagePreviewCount: 1 } : {}) });
  const meta = (id, tail = true) => ({ id, title: id === sid ? '图文提问回归' : '另一个会话', platform: 'chatgpt', workspace: 'C:/fixture',
    messageCount: id === sid ? empty ? 0 : mode === 'opening' ? 2 : 1 : 1, lastTs: 1,
    ...(tail && !(id === sid && empty) ? { lastMessage: id === sid ? listTail() : { id: 'other-question', role: 'user', body: '另一个问题', ts: 1 } } : {}) });
  function frame(view, { tail = true, partial = false, stale = false } = {}) {
    const sessions = [meta(sid, tail), meta(other, tail)];
    const active = view ? { ...sessions.find(s => s.id === view), messages: partial || view === sid && empty ? [] :
      view === sid ? mode === 'opening' ? [imageHistory, message] : [message] : [{ id: 'other-question', role: 'user', body: '另一个问题', ts: 1 }] } : null;
    return { sessions, viewSessionId: view || null, activeSession: active, ts: Date.now() + ++revision - (stale ? 60000 : 0),
      bridgeConnected: true, chatgptPortUp: true, composerLive: {}, outbox: [], outboxCounts: {},
      busyAuto: { sessions: {}, pending: [] }, waitSnapshot: { sessionRuntimeStatuses: { [sid]: { status: 'replying', since: began }, [other]: { status: 'replying', since: began } }, sessionFronts: {} } };
  }
  const emit = options => { const data = frame(options?.partial || options?.stale ? selected : null, options); for (const stream of streams) stream.write('event: state\ndata: ' + JSON.stringify(data) + '\n\n'); };
  const server = http.createServer(async (req, res) => {
    try {
      const u = new URL(req.url, 'http://fixture');
      const json = (code, data) => { if (!res.destroyed) { res.writeHead(code, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(data)); } };
      if (u.pathname === '/fixture-image/delayed.png' || u.pathname === '/fixture-image/recover.png') {
        res.setHeader('Cache-Control', 'no-store');
        if (u.pathname.endsWith('/recover.png') && ++retryReads === 1) return json(503, { error: 'fixture_image_unavailable' });
        const finish = () => { res.writeHead(200, { 'Content-Type': 'image/png' }); res.end(png); };
        waitingImages.set(u.pathname, finish);
        res.on('close', () => { if (waitingImages.get(u.pathname) === finish) waitingImages.delete(u.pathname); });
        return;
      }
      if (u.pathname === '/_account/me') return json(200, { ok: true, kind: 'phone', userId: 'media-user', email: 'fixture@example.com' });
      if (u.pathname === '/api/connection') return json(200, { ok: true, userId: 'media-user', workspaceId: 'media-workspace', generation: 1, capabilities: ['workspace-guard-v1'] });
      if (u.pathname === '/api/events') { res.writeHead(200, { 'Content-Type': 'text/event-stream' }); streams.add(res); res.on('close', () => streams.delete(res)); return res.write('event: state\ndata: ' + JSON.stringify(frame(null)) + '\n\n'); }
      let raw = ''; if (req.method === 'POST') for await (const chunk of req) raw += chunk;
      const body = raw ? JSON.parse(raw) : {};
      if (u.pathname === '/api/view' && !body.includeFrame) { selected = body.sessionId; return json(200, { ok: true }); }
      if (u.pathname === '/api/view' || u.pathname === '/api/state') {
        const post = u.pathname === '/api/view', view = post ? body.sessionId : u.searchParams.get('view');
        if (!view) return json(200, frame(null)); selected = view; detailReads++;
        if (mode === 'fail') return json(500, { ok: false, error: 'fixture history unavailable' });
        if (mode === 'slow' && post) return json(500, { ok: false, error: 'fixture history route reconnecting' });
        const data = post ? { ok: true, frame: frame(view) } : frame(view);
        if (mode === 'held' && view === sid) {
          const entry = { res, finish: () => { held.delete(entry); json(200, data); } }; held.add(entry); res.on('close', () => held.delete(entry)); return;
        }
        if (mode === 'slow' && view === sid) {
          // JSON and its PNG arrive after the old eight-second body deadline.
          const payload = JSON.stringify(data); res.writeHead(200, { 'Content-Type': 'application/json' }); res.write(payload.slice(0, 160));
          const timer = setTimeout(() => { if (!res.destroyed) res.end(payload.slice(160)); }, 9000);
          res.on('close', () => clearTimeout(timer)); return;
        }
        return json(200, data);
      }
      if (u.pathname === '/api/mirror/subscribe' || u.pathname === '/api/mirror/get') {
        return json(200, { composerId: body.composerId, order: [], steps: [] });
      }
      if (u.pathname === '/api/mirror/archive') return json(200, { sourcePending: true });
      if (u.pathname.startsWith('/api/')) return json(200, { ok: true, models: [], steps: [], clients: [], commands: [] });
      const asset = shell.resources.get(u.pathname === '/phone/' ? '/index.html' : u.pathname);
      if (!asset) return json(404, { error: 'not_found' }); res.writeHead(200, { 'Content-Type': asset.type }); res.end(asset.bytes);
    } catch (error) { errors.push(error.message); if (!res.headersSent) res.writeHead(500); res.end(); }
  });
  server.on('connection', socket => { sockets.add(socket); socket.on('close', () => sockets.delete(socket)); });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + server.address().port;
  const imageHistory = { id: 'opening-history', role: 'assistant', ts: 0, body:
    '![旧图](' + origin + '/fixture-image/delayed.png)\n\n' + Array.from({ length: 22 }, (_, i) => '- 历史核对记录 ' + i).join('\n') };
  const finishImage = async name => {
    const route = '/fixture-image/' + name + '.png';
    const until = Date.now() + 3000;
    while (!waitingImages.has(route) && Date.now() < until) await sleep(10);
    assert.ok(waitingImages.has(route), 'No pending image request for ' + route);
    waitingImages.get(route)();
  };
  try {
    for (const [engine, type, device] of [['android-chromium', chromium, 'Pixel 5'], ['iphone-webkit', webkit, 'iPhone 13']]) {
      if (selectedEngine && selectedEngine !== engine) continue;
      const browser = await type.launch({ headless: true, ...(type === chromium && process.platform === 'win32' ? { executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe' } : {}) });
      try {
        for (const scenario of ['stale-detail', 'slow-body', 'remote-image', 'entry-anchor', 'reader-anchor']) {
          if (selectedScenario && selectedScenario !== scenario) continue;
          const opening = scenario.endsWith('-anchor');
          mode = opening ? 'opening' : scenario === 'stale-detail' ? 'fail' : scenario === 'slow-body' ? 'slow' : 'remote';
          message = originalMessage;
          if (mode === 'slow') message = { ...message, body: imageBody.replace(caption, '[图片]\n\n' + caption) };
          if (mode === 'remote') message = { ...message, body: `![慢图](${origin}/fixture-image/delayed.png)\n\n![等待恢复的图](${origin}/fixture-image/recover.png)\n\n${caption}` };
          if (opening) message = { ...message, body: caption };
          selected = null; empty = false; detailReads = 0; retryReads = 0;
          const context = await browser.newContext({ ...devices[device], serviceWorkers: 'block' });
          const page = await context.newPage(); page.setDefaultTimeout(18000); page.on('pageerror', error => errors.push(error.message));
          await context.addInitScript(() => { localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'); localStorage.setItem('linger.mobile.theme.v1', 'light'); });
          try {
            await page.goto(origin + '/phone/#s=media-fixture', { waitUntil: 'domcontentloaded' });
            await page.locator('.session-item[data-session-id="' + sid + '"]').tap();
            if (opening) {
              const history = page.locator('#messages [data-msg-id="opening-history"]');
              await history.locator('.message-image-loading').waitFor();
              await page.evaluate(() => document.fonts.ready);
              await sleep(320);
              const readPosition = () => page.locator('#messages').evaluate(box => ({
                top: box.scrollTop,
                gap: box.scrollHeight - box.clientHeight - box.scrollTop,
                visible: box.querySelector('[data-msg-id="image-question"]').getBoundingClientRect().bottom <= box.getBoundingClientRect().bottom + 1,
              }));
              assert.ok((await readPosition()).visible, 'Latest question starts in view');
              if (scenario === 'reader-anchor') {
                await page.locator('#messages').evaluate(box => {
                  box.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', bubbles: true }));
                  box.scrollTop = 0;
                });
                await sleep(40);
              }
              const before = await readPosition();
              await finishImage('delayed');
              await page.waitForFunction(() => document.querySelector('#messages .md-image')?.naturalWidth > 0);
              await sleep(150);
              const after = await readPosition();
              if (scenario === 'entry-anchor') assert.ok(after.visible && after.gap < 2, JSON.stringify({ before, after }));
              else assert.equal(after.top, before.top, 'A user reading history owns the scroll position');
              results.push({ engine, scenario, before, after, detailReads });
              continue;
            }
            if (scenario === 'remote-image') {
              const delayed = page.locator('#messages .message-image').first();
              const failed = page.locator('#messages .message-image').nth(1);
              const loading = delayed.locator('.message-image-loading');
              const retry = failed.getByRole('button', { name: '重新加载图片' });
              await retry.waitFor();
              await loading.waitFor();
              assert.equal(await page.locator('#chat-loading').isVisible(), false);
              assert.equal(await page.locator('#execution-sync').isVisible(), false);
              assert.match(await loading.innerText(), /正在加载图片/);
              assert.match(await failed.locator('.message-image-error').innerText(), /图片加载失败/);
              const spinner = loading.locator('.chat-load-spinner');
              const before = await spinner.evaluate(el => {
                const animation = el.getAnimations()[0];
                animation.playbackRate = .1;
                window.__imageMotion = animation;
                return { time: Number(animation.currentTime), transform: getComputedStyle(el).transform };
              });
              emit({ tail: false });
              await page.waitForFunction(before => {
                const target = window.__imageMotion.effect.target;
                return target.isConnected && target.getAnimations()[0] === window.__imageMotion &&
                  Number(window.__imageMotion.currentTime) > before.time + 16 &&
                  getComputedStyle(target).transform !== before.transform;
              }, before, { timeout: 3000 });
              await page.emulateMedia({ reducedMotion: 'reduce' });
              assert.equal(await spinner.evaluate(el => getComputedStyle(el).animationName), 'none');
              assert.match(await loading.innerText(), /正在加载图片/);
              await page.screenshot({ path: path.join(out, engine + '-image-loading.png') });
              await page.setViewportSize({ width: 320, height: 680 });
              const retryBox = await retry.boundingBox();
              assert.ok(retryBox.width >= 44 && retryBox.height >= 44 && retryBox.x + retryBox.width <= 320);
              await page.emulateMedia({ reducedMotion: 'no-preference' });
              if (engine === 'iphone-webkit') await retry.tap();
              else await retry.press('Enter');
              await failed.locator('.message-image-loading').waitFor();
              assert.equal(await retry.isVisible(), false);
              assert.equal(await failed.locator('.chat-load-spinner').evaluate(el => getComputedStyle(el).animationName), 'linger-spin');
              await finishImage('recover'); await finishImage('delayed');
              await page.waitForFunction(() => {
                const imgs = Array.from(document.querySelectorAll('#messages img'));
                return imgs.length === 2 && imgs.every(img => img.naturalWidth >= 200);
              });
              await loading.waitFor({ state: 'hidden' });
              assert.equal(await page.locator('#messages .message-image-status').count(), 0);
              assert.equal(retryReads, 2, 'Retry reads just the failed image once more');
              await failed.locator('img').tap();
              await page.locator('#image-lightbox:not([hidden])').waitFor();
              results.push({ engine, scenario, motion: true, reducedMotion: true, retriedImage: true, detailReads });
              continue;
            }
            await page.waitForFunction(caption => document.querySelector('#messages .msg-user')?.textContent.includes(caption), caption, { timeout: 3000 });
            if (scenario === 'slow-body') {
              const preview = page.locator('#messages .message-image.is-preview');
              await preview.locator('.message-image-loading').waitFor();
              assert.equal(await preview.count(), 1, 'The literal [图片] in the caption stays text');
              assert.match(await page.locator('#messages .msg-user').innerText(), /\[图片\]/);
              assert.equal(await page.locator('#messages .msg-copy').isDisabled(), true);
              assert.equal(await page.locator('#messages .msg-resend').isDisabled(), true);
              await page.screenshot({ path: path.join(out, engine + '-attachment-preview.png') });
            }
            await page.evaluate(caption => {
              window.__mediaSamples = []; window.__watchMedia = true;
              const tick = () => { if (!window.__watchMedia) return; window.__mediaSamples.push(document.querySelector('#messages .msg-user')?.textContent.includes(caption) === true); requestAnimationFrame(tick); }; tick();
            }, caption);
            // New metadata can omit the tail entirely between process updates.
            emit({ tail: false }); await sleep(100); emit({ tail: true });
            if (scenario === 'stale-detail') {
              await page.locator('#chat-load-error:not([hidden])').waitFor();
              await page.locator('#messages .message-image.is-preview .message-image-error').waitFor();
              emit({ stale: true });
              await page.waitForFunction(() => document.querySelector('#messages img')?.naturalWidth >= 200);
              assert.equal(await page.locator('#chat-load-error').isVisible(), false, 'A recovered full transcript clears its old load error');
              for (const entry of [...held]) entry.finish(); mode = 'ok';
            } else await page.waitForFunction(() => document.querySelector('#messages img')?.naturalWidth >= 200, { timeout: 16000 });
            assert.equal(await page.locator('#messages .msg-copy').isEnabled(), true);
            assert.equal(await page.locator('#messages .msg-resend').isEnabled(), true);
            await page.locator('#messages img').scrollIntoViewIfNeeded();
            const box = await page.locator('#messages img').boundingBox(); assert.ok(box.width > 100 && box.height > 100, JSON.stringify(box));
            await page.evaluate(() => { window.__mediaImage = document.querySelector('#messages img'); window.__mediaUser = document.querySelector('#messages .msg-user'); });
            for (let i = 0; i < 12; i++) { emit({ tail: i % 2 === 0, partial: i % 3 === 0 }); await sleep(60); }
            const stable = await page.evaluate(() => ({ sameImage: window.__mediaImage === document.querySelector('#messages img'), sameUser: window.__mediaUser === document.querySelector('#messages .msg-user'),
              decoded: document.querySelector('#messages img')?.naturalWidth, misses: window.__mediaSamples.filter(v => !v).length }));
            assert.equal(stable.sameImage, true); assert.equal(stable.sameUser, true); assert.ok(stable.decoded >= 200); assert.equal(stable.misses, 0, JSON.stringify(stable));
            await page.evaluate(() => { window.__watchMedia = false; });
            await page.locator('#messages img').tap(); await page.locator('#image-lightbox:not([hidden])').waitFor();
            await page.locator('#image-lightbox').tap({ position: { x: 8, y: 8 } });
            await page.locator('#image-lightbox').waitFor({ state: 'hidden' });
            for (const width of [320, 390, 430]) { await page.setViewportSize({ width, height: 844 }); await page.evaluate(width => { document.documentElement.dataset.theme = width === 430 ? 'dark' : 'light'; }, width); await page.screenshot({ path: path.join(out, engine + '-' + scenario + '-' + width + '.png') }); }
            results.push({ engine, scenario, stable, imageBox: box, detailReads, modelCalls: 0 });
          } finally { await context.close(); for (const entry of [...held]) entry.res.destroy(); }
        }
      } finally { await browser.close(); }
    }
    const hashes = Object.fromEntries(['/app.js', '/accounts.js', '/index.html'].map(route => [route, crypto.createHash('sha256').update(shell.resources.get(route).bytes).digest('hex')]));
    assert.deepEqual(errors, []); fs.writeFileSync(path.join(out, 'media-result.json'), JSON.stringify({ ok: true, hashes, results }, null, 2));
    console.log(JSON.stringify({ ok: true, results, out }));
  } finally { for (const stream of streams) stream.destroy(); for (const socket of sockets) socket.destroy(); await new Promise(resolve => server.close(resolve)); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
