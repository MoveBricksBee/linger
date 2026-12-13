// Shipped phone shell, with only the recycle and status routes controlled locally.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const runtime = require('./decision-test-runtime.cjs');

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' },
    windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timeout = setTimeout(() => reject(Error(log || 'Mock startup timed out')), 10000);
      const finish = (error, value) => { clearTimeout(timeout); error ? reject(error) : resolve(value); };
      mock.once('error', finish);
      mock.stderr.on('data', chunk => { log += chunk; });
      mock.stdout.on('data', chunk => {
        log += chunk;
        const url = log.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0];
        if (url) finish(null, url);
      });
    });
    const post = (route, body) => fetch(origin + route, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    });
    await post('/mock/workflow-runs', []);
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true });
    const page = await browser.newPage();
    page.setDefaultTimeout(6000);
    await page.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
    await page.setRequestInterception(true);
    let reads = 0;
    let restoreCalls = 0;
    const pending = [];
    const rows = [{ id: 'trash-a', title: '归档 A' }, { id: 'trash-b', title: '归档 B' }];
    const json = (request, body, status = 200) => request.respond({
      status, contentType: 'application/json', body: JSON.stringify(body),
    });
    page.on('request', request => {
      const route = new URL(request.url()).pathname;
      if (route === '/api/sessions/trash') {
        if (++reads === 1) return json(request, { ok: false }, 503);
        if (reads === 2) { pending.push(request); return; }
        return json(request, { ok: true, sessions: rows.slice(1) });
      }
      if (route === '/api/sessions/restore') {
        const body = JSON.parse(request.postData());
        assert.equal(body.sessionId, 'trash-a');
        restoreCalls++;
        return json(request, { ok: true, restored: true });
      }
      return request.continue();
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item');
    await page.$eval('#list-tools-trigger', element => element.click());
    await page.click('#session-archive-button');
    const retry = '#session-trash-items [data-archive-retry]';
    await page.waitForSelector(retry, { visible: true });
    await page.focus(retry);
    await page.keyboard.press('Enter');
    const fallback = await page.evaluate(() => document.activeElement.id);
    assert.ok(['session-archive-back', 'session-tab-trash'].includes(fallback), fallback);
    await page.waitForFunction(() => document.getElementById('session-trash-status').textContent.includes('正在读取'));
    assert.equal(await page.$eval('#session-trash-status', el => el.getAttribute('role')), 'status');
    for (let n = 0; n < 50 && !pending.length; n++) await new Promise(resolve => setTimeout(resolve, 25));
    assert.equal(pending.length, 1);
    await json(pending.shift(), { ok: true, sessions: rows });
    await page.waitForFunction(() => document.activeElement?.dataset.archiveRestore === 'trash-a');
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.activeElement?.dataset.archiveRestore === 'trash-b');
    assert.equal(restoreCalls, 1);
    await page.click('#session-archive-back');
    await page.waitForFunction(() => !document.getElementById('session-archive-page').open);

    const action = await page.$eval('.swipe-wrap', row => row.dataset.sessionId);
    assert.ok(action);
    await page.focus('.swipe-wrap .session-item');
    await page.keyboard.press('Delete');
    await page.waitForFunction(() => document.activeElement?.classList.contains('swipe-delete'));
    await page.evaluate(() => { window.__oldTrashTestButton = document.activeElement; });
    await post('/mock/connection', { cdpConnected: false });
    await page.waitForFunction(() => window.__oldTrashTestButton && !window.__oldTrashTestButton.isConnected);
    assert.deepEqual(await page.evaluate(() => [
      document.activeElement?.classList.contains('swipe-delete'),
      document.activeElement?.closest('.swipe-wrap')?.dataset.sessionId,
    ]), [true, action]);
    console.log('Phone recycle focus passed: announced retry, restore advances focus, and realtime redraw keeps row action.');
  } finally {
    try { await browser?.close(); }
    finally {
      if (mock.exitCode === null && mock.signalCode === null) {
        const done = once(mock, 'exit');
        mock.kill();
        await done;
      }
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
