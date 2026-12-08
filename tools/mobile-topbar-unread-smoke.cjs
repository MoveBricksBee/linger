// Separate mobile browser: compact header and cross-client unread navigation.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const out = path.resolve(__dirname, '../.linger-recon/topbar-unread');

(async () => {
  fs.mkdirSync(out, { recursive: true });
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0', LINGER_MOBILE_NAVIGATION_FIXTURE: '1' },
    windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error(log || 'Mock startup timeout')), 10000);
      mock.once('error', error => { clearTimeout(timer); reject(error); });
      mock.stderr.on('data', bytes => { log += bytes; });
      mock.stdout.on('data', bytes => {
        log += bytes;
        const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'] });
    const page = await browser.newPage(), errors = [];
    page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
    await page.evaluateOnNewDocument(() => {
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.statusFilter.v1', 'waitingUser');
      localStorage.setItem('linger.mobile.dnd.v1', '1');
    });
    await page.goto(origin + '/#k=mock', { waitUntil: 'networkidle2' });
    await page.waitForSelector('#engine-more .engine-unread-dot');
    const tap = async selector => {
      const point = await page.$eval(selector, node => {
        const r = node.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
        const hit = document.elementFromPoint(x, y);
        return { x, y, reachable: r.width > 0 && r.height > 0 && (hit === node || node.contains(hit)) };
      });
      assert.ok(point.reachable, selector + ' touch target is reachable');
      await page.touchscreen.tap(point.x, point.y);
    };
    const isOpen = () => page.$eval('#unread-panel', node => !node.hidden);
    const initialCount = Number((await page.$eval('#turn-badge', node => node.textContent)).replace('全部未读 ', ''));
    assert.ok(initialCount > 20, 'Long unread list includes multiple clients');
    assert.equal(await page.$('#engine-more .engine-unread-count'), null);
    assert.equal(await page.$('#engine-more .engine-waiting-badge'), null);
    const waits = await page.$eval('[data-status="waitingUser"]', node => node.textContent);

    for (const theme of ['light', 'dark']) {
      await page.evaluate(theme => lingerMobileApplyTheme(theme), theme);
      for (const width of [320, 390, 430]) {
        await page.setViewport({ width, height: 844, isMobile: true, hasTouch: true, deviceScaleFactor: 2 });
        const bounds = await page.evaluate(() => {
          const box = selector => document.querySelector(selector).getBoundingClientRect().toJSON();
          return { header: box('#list-topbar'), client: box('#engine-more'), badge: box('#turn-badge'), tools: box('.topbar-right'),
            pageWidth: document.documentElement.scrollWidth };
        });
        assert.ok(bounds.pageWidth <= width && bounds.client.right <= bounds.tools.left + 1, JSON.stringify(bounds));
        assert.ok(bounds.header.height <= 72 && bounds.badge.height >= 44 && bounds.badge.width >= 44, JSON.stringify(bounds));
        await page.waitForFunction(() => document.querySelectorAll('.unread-panel').length === 1);
        await page.screenshot({ path: path.join(out, width + '-' + theme + '.png'), captureBeyondViewport: false });
        await tap('#turn-badge');
        assert.equal(await isOpen(), true);
        const panel = await page.$eval('#unread-panel', node => {
          const r = node.getBoundingClientRect(), list = document.getElementById('unread-list');
          return { left: r.left, right: r.right, bottom: r.bottom, scrolls: list.scrollHeight > list.clientHeight };
        });
        assert.ok(panel.left >= 0 && panel.right <= width && panel.bottom <= 844 && panel.scrolls, JSON.stringify(panel));
        assert.equal(await page.$$eval('.unread-item', rows => rows.length), initialCount);
        const platforms = await page.$$eval('.unread-item-meta', rows => [...new Set(rows.map(row => row.textContent))]);
        assert.ok(platforms.includes('ChatGPT') && platforms.includes('Cursor'), JSON.stringify(platforms));
        if (width === 390) {
          await page.waitForFunction(() => document.getElementById('unread-panel').getAnimations().every(animation => animation.playState === 'finished'));
          await page.screenshot({ path: path.join(out, 'unread-' + theme + '.png'), captureBeyondViewport: false });
        }
        await tap('#unread-close');
        assert.equal(await page.evaluate(() => document.activeElement.id), 'turn-badge');
      }
    }
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.focus('#turn-badge'); await page.keyboard.press('Enter');
    assert.equal(await isOpen(), true);
    await page.keyboard.press('Escape');
    assert.equal(await isOpen(), false);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'turn-badge');
    await tap('#turn-badge'); await tap('#turn-badge');
    assert.equal(await isOpen(), false, 'Trigger toggles the list closed');
    await tap('#turn-badge'); await tap('#engine-more');
    assert.equal(await isOpen(), false, 'Outside tap closes unread list');
    await tap('#engine-more-close');

    await page.evaluate(() => {
      const trigger = document.getElementById('turn-badge');
      for (let i = 0; i < 7; i++) trigger.click();
    });
    await page.waitForFunction(() => document.querySelectorAll('.unread-panel').length === 1
      && document.getElementById('unread-panel').getAnimations().every(animation => animation.playState === 'finished'));
    assert.equal(await isOpen(), true, 'Rapid reversal keeps the final open intent');
    await tap('#unread-close');
    await page.waitForFunction(() => document.querySelectorAll('.unread-panel').length === 1);

    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await tap('#turn-badge');
    const target = '[data-unread-session="cursor-waitingUser"]';
    await page.$eval(target, node => node.scrollIntoView({ block: 'nearest' }));
    await tap(target);
    await page.waitForFunction(() => !document.getElementById('chat-screen').hidden);
    assert.equal(await isOpen(), false);
    assert.equal(await page.$eval('#engine-more', node => node.dataset.engine), 'cursor', 'Unread navigation switches to the session client');
    assert.equal(await page.$eval('#turn-badge', node => node.textContent), '全部未读 ' + (initialCount - 1), 'Reading clears exactly one unread');
    await tap('#back-btn');
    await page.waitForFunction(() => !document.getElementById('list-screen').hidden);
    assert.equal(await page.$eval('[data-status="waitingUser"]', node => node.textContent), waits,
      'Reading one reply does not reduce the waiting count');
    await tap('#engine-more');
    assert.ok((await page.$eval('#engine-more-menu [data-engine="cursor"] .engine-more-count', node => node.textContent)).startsWith('待回复 '),
      'Reading leaves the real waiting state intact');
    await tap('#engine-more-close');
    await tap('#turn-badge');
    await page.setViewport({ width: 844, height: 390, isMobile: true, hasTouch: true });
    await page.waitForFunction(() => document.getElementById('unread-panel').getBoundingClientRect().bottom <= 390);
    assert.equal(await page.$(target), null, 'Read session is absent when reopened');
    const focusedId = await page.$eval('.unread-item', node => { node.focus(); return node.dataset.unreadSession; });
    await page.evaluate(() => fetch('/mock/turn', { method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ sessionId: 's2' }) }));
    await page.waitForSelector('[data-unread-session="s2"]');
    assert.equal(await page.evaluate(() => document.activeElement.dataset.unreadSession), focusedId,
      'Incoming state preserves keyboard focus in the unread list');
    // Remove fixture sessions through the mock backend to verify the live zero state.
    await page.evaluate(async () => {
      const state = await fetch('/api/state').then(response => response.json());
      await fetch('/api/sessions/delete', { method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ sessionIds: state.sessions.map(session => session.id) }) });
    });
    await page.waitForFunction(() => document.getElementById('turn-badge').hidden);
    assert.equal(await isOpen(), false, 'Live zero state closes the open panel');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'engine-more', 'Hidden badge returns focus to the client selector');
    assert.equal(await page.$('#engine-more .engine-unread-dot'), null, 'No other-client unread leaves no dot');
    assert.deepEqual(errors, []);
    console.log('PASS compact topbar: six theme/width renders, 44px targets, cross-client list/scroll/rotation, keyboard/touch/dismiss, reduced motion, read-vs-wait counts and zero state. Screenshots: ' + out);
  } finally {
    if (browser) await browser.close();
    if (mock.exitCode === null && mock.signalCode === null) {
      const exited = once(mock, 'exit'); mock.kill(); await exited;
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
