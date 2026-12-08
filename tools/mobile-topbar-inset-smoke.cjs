// Phone viewport and topbar in WebKit. The native status bar requires an iPhone.
'use strict';
const assert = require('node:assert/strict');
const cp = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');

const spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
require('node:module').syncBuiltinESMExports();
const { webkit, devices } = require(process.env.LINGER_PLAYWRIGHT_MODULE || 'D:/Python/Lib/site-packages/playwright/driver/package');

const cases = [
  { device: 'iPhone 13 Pro Max', theme: 'light', safeTop: 0 },
  { device: 'iPhone 13', theme: 'dark', safeTop: 0, standalone: true },
  { device: 'iPhone SE', theme: 'light', safeTop: 20, standalone: true },
  { device: 'iPhone 13 landscape', theme: 'light', safeTop: 0 },
  { device: 'iPad Mini', theme: 'dark', safeTop: 0, standalone: true },
  { device: 'Pixel 7', theme: 'dark', safeTop: 0 },
];
const screenshotDir = process.argv[2];

async function checkTopbar(page, selector, expectedPadding, controls) {
  const layout = await page.locator(selector).evaluate((header, selectors) => {
    const bounds = header.getBoundingClientRect();
    const style = getComputedStyle(header);
    return {
      paddingTop: parseFloat(style.paddingTop),
      background: style.backgroundColor,
      filters: [style.filter, style.backdropFilter || style.webkitBackdropFilter],
      controls: selectors.map(selector => {
        const node = header.querySelector(selector);
        const rect = node.getBoundingClientRect();
        const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
        return rect.top >= bounds.top + parseFloat(style.paddingTop) - 1
          && rect.left >= 0 && rect.right <= innerWidth + 1 && rect.bottom <= bounds.bottom + 1
          && (hit === node || node.contains(hit));
      }),
    };
  }, controls);
  assert.equal(layout.paddingTop, expectedPadding, selector + ' top inset');
  assert.match(layout.background, /^rgb\(/, selector + ' has an opaque background');
  assert.deepEqual(layout.filters, ['none', 'none'], selector + ' has no blur filter');
  assert.ok(layout.controls.every(Boolean), selector + ' controls are inside and reachable');
}

(async () => {
  const mock = cp.spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let output = '';
      const startup = setTimeout(() => reject(Error('Mock did not start: ' + output)), 10000);
      mock.once('error', error => { clearTimeout(startup); reject(error); });
      mock.once('exit', code => { clearTimeout(startup); reject(Error('Mock exited with ' + code)); });
      mock.stderr.on('data', chunk => { output += chunk; });
      mock.stdout.on('data', chunk => {
        output += chunk;
        const url = output.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (url) { clearTimeout(startup); resolve(url[0]); }
      });
    });
    browser = await webkit.launch();
    if (screenshotDir) fs.mkdirSync(screenshotDir, { recursive: true });

    for (const { device, theme, safeTop, standalone } of cases) {
      const iphone = device.startsWith('iPhone');
      const context = await browser.newContext({ ...devices[device], reducedMotion: 'reduce', serviceWorkers: 'block' });
      try {
        await context.addInitScript(({ theme, standalone }) => {
          if (standalone) Object.defineProperty(navigator, 'standalone', { value: true });
          localStorage.setItem('linger.mobile.theme.v1', theme);
        }, { theme, standalone });
        const page = await context.newPage();
        const errors = [];
        page.on('pageerror', error => errors.push(error.message));
        page.setDefaultTimeout(10000);
        await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
        const session = page.locator('.session-item[data-session-id="s1"]');
        await session.waitFor();

        const viewport = page.locator('meta[name="viewport"]');
        const statusBar = page.locator('meta[name="apple-mobile-web-app-status-bar-style"]');
        assert.equal(await viewport.getAttribute('content'),
          'width=device-width, initial-scale=1' + (iphone ? '' : ', viewport-fit=cover'));
        assert.equal(await statusBar.count(), iphone ? 0 : 1);
        if (!iphone) assert.equal(await statusBar.getAttribute('content'), 'black-translucent');
        if (iphone && standalone && theme === 'dark') {
          await page.evaluate(() => lingerMobileApplyTheme('light'));
          assert.equal(await statusBar.count(), 0, 'An iPhone theme switch keeps the system status bar');
          await page.evaluate(() => lingerMobileApplyTheme('dark'));
          assert.equal(await statusBar.count(), 0, 'Dark mode keeps the system status bar');
        }

        // The desktop WebKit runner cannot supply iOS's native safe-area env values.
        await page.addStyleTag({ content: ':root { --safe-t: ' + safeTop + 'px; }' });
        assert.equal(await page.locator('html').getAttribute('data-theme'), theme);
        await checkTopbar(page, '#list-topbar', safeTop + 4, ['#engine-more', '#compose-btn']);
        await page.locator('#list-tools-trigger').tap();
        const menu = page.locator('.list-tools-menu');
        await menu.waitFor();
        assert.ok(await menu.evaluate(node => node.getBoundingClientRect().bottom <= innerHeight),
          'List actions fit under the inset on ' + device);
        await page.locator('#list-tools-trigger').tap();

        await session.tap();
        const title = page.locator('#chat-title');
        await title.waitFor();
        await checkTopbar(page, '#chat-screen > .topbar', safeTop + 10,
          ['#back-btn', '#chat-title', '.chat-more-entry']);
        if (screenshotDir) {
          await page.evaluate(() => document.fonts.ready);
          await page.locator('#chat-screen > .topbar').screenshot({
            path: path.join(screenshotDir, device + '-' + theme + '.png'),
          });
        }
        await page.locator('.chat-more-entry').tap();
        await page.locator('#chat-actions-menu').waitFor();
        await page.locator('.chat-more-entry').tap();
        if (iphone && standalone && theme === 'dark') {
          await page.locator('#input').focus();
          const composerFits = await page.evaluate(() => {
            const viewport = window.visualViewport;
            const keyboardTop = Math.round(viewport.height * 0.62);
            Object.defineProperty(viewport, 'height', { configurable: true, value: keyboardTop });
            try {
              viewport.dispatchEvent(new Event('resize'));
              const input = document.getElementById('input').getBoundingClientRect();
              return input.height > 0 && input.top >= 0 && input.bottom <= keyboardTop;
            } finally {
              delete viewport.height;
              viewport.dispatchEvent(new Event('resize'));
            }
          });
          assert.ok(composerFits, 'Composer stays above a shortened iPhone visual viewport');
        }
        await page.locator('#back-btn').tap();
        await session.waitFor();
        assert.deepEqual(errors, [], device + ' page errors');
        console.log(device + ' ' + theme + ': list and chat topbars passed');
      } finally { await context.close(); }
    }
  } finally {
    try {
      if (browser) await browser.close();
    } finally {
      if (mock.pid && mock.exitCode === null && mock.signalCode === null) {
        const exited = once(mock, 'exit');
        mock.kill();
        await exited;
      }
    }
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
