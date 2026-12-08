// Isolated SSE regression: an established phone keeps its history through a
// relay 503, shows the inline reconnect state, then consumes new frames.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const { spawn } = require('node:child_process');
const runtime=require('./decision-test-runtime.cjs'),puppeteer=runtime.puppeteer();

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let output = '';
      const timer = setTimeout(() => reject(Error('Mobile mock failed to start: ' + output)), 10000);
      mock.once('error', reject);
      mock.once('exit', code => reject(Error('Mobile mock exited: ' + code + ' ' + output)));
      mock.stderr.on('data', chunk => { output += chunk; });
      mock.stdout.on('data', chunk => {
        output += chunk;
        const match = output.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await puppeteer.launch({ executablePath: runtime.browserPath(),
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [], eventResponses = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('response', response => { if (new URL(response.url()).pathname === '/api/events') eventResponses.push(response.status()); });
    page.setDefaultTimeout(10000);
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: false });
    await page.evaluateOnNewDocument(() => {
      window.__receivedFrames = 0;
      const NativeEventSource = window.EventSource;
      window.EventSource = class extends NativeEventSource {
        constructor(...args) { super(...args); this.addEventListener('state', () => { window.__receivedFrames++; }); }
      };
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-item[data-session-id="s1"]');
    await page.$eval('.session-item[data-session-id="s1"]', element => element.click());
    await page.waitForSelector('#chat-screen:not([hidden])');
    await page.waitForFunction(() => document.querySelectorAll('#messages .msg-user, #messages .msg-assistant').length > 0
      && document.getElementById('flight-overlay').hidden);
    const history = await page.$eval('#messages', element => element.textContent);
    const initialFrames = await page.evaluate(() => window.__receivedFrames);
    assert.ok(initialFrames > 0, 'The phone must receive a real SSE frame before going offline');

    const reconnected = page.waitForResponse(response => new URL(response.url()).pathname === '/api/events' && response.status() === 200,
      { timeout: 15000 });
    await page.evaluate(() => fetch('/mock/offline', { method: 'POST', body: JSON.stringify({ ms: 2000 }) }));
    await page.waitForFunction(() => document.getElementById('conn-inline-chat').classList.contains('show')
      && document.getElementById('app').classList.contains('is-offline'));
    assert.equal(await page.$eval('#conn-inline-chat .conn-text', element => element.textContent), '正在重连…');
    assert.equal(await page.$eval('#flight-overlay', element => element.hidden), true, 'Reconnect must not cover the saved history');
    assert.equal(await page.$eval('#messages', element => element.textContent), history, 'Saved history remains readable while offline');
    await reconnected;
    await page.waitForFunction(before => window.__receivedFrames > before
      && !document.getElementById('app').classList.contains('is-offline')
      && !document.getElementById('conn-inline-chat').classList.contains('show'), {}, initialFrames);
    const afterReconnect = await page.evaluate(() => window.__receivedFrames);
    await page.evaluate(() => fetch('/mock/turn', { method: 'POST', body: JSON.stringify({ sessionId: 's2' }) }));
    await page.waitForFunction(before => window.__receivedFrames > before, {}, afterReconnect);
    assert.equal(await page.$eval('#flight-overlay', element => element.hidden), true);
    assert.ok(eventResponses.filter(status => status === 200).length >= 2, 'A fresh SSE connection must be opened');
    assert.deepEqual(errors, [], 'Reconnect must not throw UI errors');
    console.log('mobile reconnect passed: existing frame, inline disconnect, dimmed page, preserved history, no cover, automatic reconnect and new frames');
  } finally {
    if (browser) await browser.close();
    mock.kill();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
