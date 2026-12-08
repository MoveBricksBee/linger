// Isolated phone regression: deleting an empty project shell must survive SSE and reload.
'use strict';
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

const root = path.resolve(__dirname, '../src-tauri/src/mobile/web');
const shots = path.join(process.env.TEMP, 'linger-group-delete-shots');
fs.mkdirSync(shots, { recursive: true });
const workspace = 'C:/fixture/empty-project';
const key = workspace.toLowerCase();
const head = '.group-head[data-group-key="' + key + '"]';
let sessions = [{ id: 'cursor-fixture', platform: 'cursor', workspace, title: 'Other client', lastTs: 1 }];
const streams = new Set(), deletes = [];
const frame = () => ({ sessions, bridgeConnected: true, chatgptPortUp: true,
  waitSnapshot: { queueLength: 0, sessionQueueCounts: {}, sessionFronts: {}, sessionRuntimeStatuses: {} },
  composerLive: {}, busyAuto: { sessions: {}, sent: {}, pending: [], draftSessionIds: [] }, ts: Date.now() });
const push = () => { for (const res of streams) res.write('event: state\ndata: ' + JSON.stringify(frame()) + '\n\n'); };
const server = http.createServer(async (req, res) => {
  const route = new URL(req.url, 'http://localhost').pathname;
  const json = value => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(value)); };
  let raw = ''; for await (const chunk of req) raw += chunk;
  if (route === '/api/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    streams.add(res); res.on('close', () => streams.delete(res)); return push();
  }
  if (route === '/api/state') return json(frame());
  if (route === '/api/sessions/delete') {
    const ids = JSON.parse(raw).sessionIds;
    deletes.push(ids); sessions = sessions.filter(s => !ids.includes(s.id));
    json({ ok: true, deleted: ids.length }); return push();
  }
  if (route.startsWith('/api/')) return json({ ok: true, commands: [], models: [], steps: [], order: [] });
  const file = path.join(root, route === '/' ? 'index.html' : route.slice(1));
  if (!file.startsWith(root + path.sep) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', file.endsWith('.js') ? 'text/javascript' : file.endsWith('.css') ? 'text/css' : file.endsWith('.html') ? 'text/html' : 'application/octet-stream');
  res.end(fs.readFileSync(file));
});

(async () => {
  let browser;
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu', '--disable-features=OverscrollHistoryNavigation'] });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(error.message));
    page.on('dialog', async dialog => { errors.push('Unexpected browser dialog: ' + dialog.message()); await dialog.dismiss(); });
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: false });
    await page.evaluateOnNewDocument(() => {
      if (!localStorage.getItem('linger.mobile.clientEngine.v1')) localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      window.__frames = 0;
      const NativeEventSource = window.EventSource;
      window.EventSource = class extends NativeEventSource {
        constructor(...args) { super(...args); this.addEventListener('state', () => window.__frames++); }
      };
    });
    const tap = selector => page.$eval(selector, el => el.click());
    const swipe = async (selector, dx, dy = 0) => {
      const point = await page.$eval(selector, el => {
        const box = el.getBoundingClientRect();
        return { x: box.x + box.width * 0.65, y: box.y + box.height / 2 };
      });
      await page.mouse.move(point.x, point.y); await page.mouse.down();
      await page.mouse.move(point.x + dx, point.y + dy, { steps: 12 });
      await page.mouse.up();
      await new Promise(resolve => setTimeout(resolve, 250));
    };
    const openDelete = async () => {
      await swipe(head, -72);
      assert.equal(await page.$eval(head, el => el.classList.contains('open')), true, 'Left swipe reveals delete');
      await page.click(head + ' .group-del');
      await page.waitForSelector('#group-delete-dialog[open]');
      assert.equal(await page.$eval('#group-delete-dialog', el => el.matches(':modal')), true);
      assert.equal(await page.evaluate(() => document.activeElement.id), 'group-delete-cancel', 'Cancel has initial focus');
    };
    const chooseEngine = async engine => {
      const selector = '[data-engine="' + engine + '"]';
      if (!await page.$('#engine-filter ' + selector)) await tap('#engine-more');
      await tap('#engine-filter ' + selector + ', #engine-more-menu:not([hidden]) ' + selector);
    };
    const sync = async () => {
      const before = await page.evaluate(() => window.__frames);
      push(); await page.waitForFunction(before => window.__frames > before, {}, before);
    };
    await page.goto('http://127.0.0.1:' + server.address().port + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector(head + ' .group-del');
    assert.equal(await page.$eval(head + ' .group-count', el => el.textContent), '0');
    assert.equal(await page.$eval(head + ' .group-del', el => getComputedStyle(el).visibility), 'hidden', 'No permanent delete cross');
    const cdp = await page.createCDPSession();
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 });
    const touchSwipe = async (dx, dy, cancel = false) => {
      const point = await page.$eval(head, el => {
        const box = el.getBoundingClientRect(); return { x: box.x + box.width * 0.6, y: box.y + box.height / 2 };
      });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
      for (let step = 1; step <= 8; step++) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: point.x + dx * step / 8, y: point.y + dy * step / 8 }] });
        if (step === 4) await sync();
      }
      await cdp.send('Input.dispatchTouchEvent', { type: cancel ? 'touchCancel' : 'touchEnd', touchPoints: [] });
      if (dx > 0) {
        const closingFrames = await page.$eval(head, async el => {
          const frames = [];
          for (let i = 0; i < 4; i++) {
            frames.push(getComputedStyle(el.querySelector('.group-del')).visibility);
            await new Promise(requestAnimationFrame);
          }
          return frames;
        });
        assert.deepEqual(closingFrames, ['hidden', 'hidden', 'hidden', 'hidden'], 'Right-swipe close hides delete immediately, with no delayed red afterimage');
      }
      await new Promise(resolve => setTimeout(resolve, 280));
    };
    await touchSwipe(4, 32);
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), false, 'Vertical touch does not reveal delete');
    await touchSwipe(-72, 0, true);
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), false, 'Cancelled touch closes swipe');
    await touchSwipe(-72, 0);
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), true, 'Real touch and mid-drag SSE preserve left swipe');
    assert.equal(await page.$eval(head, el => el.classList.contains('collapsed')), false, 'Touch swipe does not collapse the group');
    await touchSwipe(72, 0);
    await cdp.detach();
    await swipe(head, -20);
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), false, 'Short swipe closes');
    await swipe(head, -72);
    await sync();
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), true, 'SSE preserves the open group');
    await page.screenshot({ path: path.join(shots, 'group-swipe-dark.png') });
    await swipe(head, 72);
    assert.equal(await page.$eval(head, el => el.classList.contains('open')), false, 'Right swipe closes');
    await openDelete();
    await new Promise(resolve => setTimeout(resolve, 250));
    await page.screenshot({ path: path.join(shots, 'group-confirm-dark.png') });
    await sync();
    assert.ok(await page.$('#group-delete-dialog[open]'), 'SSE keeps confirmation open');
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'group-delete-confirm');
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'group-delete-cancel', 'Focus stays in the modal');
    await page.click('#group-delete-cancel');
    assert.ok(await page.$(head), 'Cancel keeps the empty group');
    await openDelete();
    await page.keyboard.press('Escape');
    await page.waitForSelector('#group-delete-dialog[open]', { hidden: true });
    assert.ok(await page.$(head), 'Escape cancels');
    await openDelete();
    assert.match(await page.$eval('#group-delete-title', el => el.textContent), /删除空分组/);
    await page.evaluate(() => document.documentElement.dataset.theme = 'light');
    await page.setViewport({ width: 320, height: 640, isMobile: true, hasTouch: false });
    await page.screenshot({ path: path.join(shots, 'group-confirm-light-320.png') });
    assert.ok(await page.$eval('#group-delete-dialog', el => {
      const box = el.getBoundingClientRect(); return box.left >= 0 && box.right <= innerWidth && box.bottom <= innerHeight;
    }), 'Modal fits a narrow phone');
    await page.click('#group-delete-confirm');
    await page.waitForSelector(head, { hidden: true });
    assert.deepEqual(deletes, [], 'Empty removal sends no session deletion');
    await sync();
    assert.equal(await page.$(head), null, 'Next SSE frame must not resurrect the shell');
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForFunction(() => window.__frames > 0);
    assert.equal(await page.$(head), null, 'Removal survives reload');
    await chooseEngine('kiro');
    await page.waitForSelector(head + ' .group-del');
    assert.equal(await page.$eval(head + ' .group-count', el => el.textContent), '0', 'Other engines keep their shell');
    await chooseEngine('cursor');
    await page.waitForSelector('.session-item[data-session-id="cursor-fixture"]');
    await swipe('.swipe-wrap[data-session-id="cursor-fixture"]', -130);
    assert.ok(await page.$('.swipe-wrap.open'), 'Session swipe still opens both actions');
    await swipe(head, -72);
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Opening group closes the session swipe');
    await tap(head + ' .group-name');
    assert.equal(await page.$eval(head, el => el.classList.contains('collapsed')), false, 'First tap only closes swipe');
    await tap('#select-btn');
    assert.equal(await page.$(head + ' .group-del'), null, 'Selection mode has no group delete');
    await tap('#select-cancel');
    await chooseEngine('chatgpt');
    assert.equal(await page.$(head), null);
    sessions.push({ id: 'chatgpt-fixture', platform: 'chatgpt', workspace, title: 'New session', lastTs: 2 });
    await sync();
    await page.waitForSelector(head + ' .group-del');
    await page.waitForSelector('.session-item[data-session-id="chatgpt-fixture"]');
    assert.equal(await page.$eval(head + ' .group-count', el => el.textContent), '1', 'Real sessions bring the project group back');
    await tap(head + ' .group-name');
    assert.equal(await page.$('.session-item[data-session-id="chatgpt-fixture"]'), null);
    await openDelete();
    assert.match(await page.$eval('#group-delete-description', el => el.textContent), /1 个会话/);
    await page.click('#group-delete-confirm');
    await page.waitForFunction(() => !document.querySelector('.group-head'));
    assert.deepEqual(deletes, [['chatgpt-fixture']], 'Collapsed deletion targets only current engine members');
    assert.equal(sessions.length, 1, 'Other client session is preserved');
    assert.deepEqual(errors, []);
    console.log('mobile group swipe passed: reveal/close, one open row, custom modal, focus trap, cancel/Escape, SSE, reload, engine isolation, collapsed deletion; screenshots: ' + shots);
  } finally {
    if (browser) await browser.close();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
