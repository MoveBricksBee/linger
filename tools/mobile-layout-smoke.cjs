// Responsive regressions against the real phone assets and an isolated mock.
// node tools/mobile-layout-smoke.cjs [screenshot-directory]
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const out = process.argv[2] ? path.resolve(process.argv[2]) : null;
if (out) fs.mkdirSync(out, { recursive: true });

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  const errors = [], results = [];
  try {
    const origin = await new Promise((resolve, reject) => {
      let output = '';
      const timer = setTimeout(() => reject(Error('Mock did not start: ' + output)), 10000);
      mock.once('error', reject);
      mock.once('exit', code => reject(Error('Mock exited: ' + code + ' ' + output)));
      mock.stderr.on('data', chunk => { output += chunk; });
      mock.stdout.on('data', chunk => {
        output += chunk;
        const match = output.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    browser = await puppeteer.launch({
      executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu'],
    });
    const tap = (page, selector) => page.$eval(selector, el => el.click());
    const shot = async (page, name) => { if (out) await page.screenshot({ path: path.join(out, name + '.png') }); };
    const scroll = async (page, selector, direction) => {
      await page.bringToFront();
      const r = await page.$eval(selector, el => {
        const b = el.getBoundingClientRect();
        return { x: b.right - 7, y: Math.min(innerHeight - 45, b.bottom - 45) };
      });
      const cdp = await page.createCDPSession();
      try {
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ ...r, id: 1 }] });
        const distance = Math.min(260, r.y - 75);
        for (let step = 1; step <= 12; step++) {
          await cdp.send('Input.dispatchTouchEvent', {
            type: 'touchMove', touchPoints: [{ x: r.x, y: r.y + direction * distance * step / 12, id: 1 }],
          });
          await new Promise(resolve => setTimeout(resolve, 18));
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      } finally { await cdp.detach(); }
    };
    const reachable = (page, selector) => page.$eval(selector, el => {
      const r = el.getBoundingClientRect();
      const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
      return r.width > 0 && r.height > 0 && r.top >= 0 && r.bottom <= visualViewport.height + 1
        && !!hit && (hit === el || el.contains(hit));
    });
    const listLayout = page => page.evaluate(() => {
      const b = document.querySelector('#list-topbar .brand').getBoundingClientRect();
      const t = document.querySelector('#list-topbar .topbar-right').getBoundingClientRect();
      const row = document.querySelector('.session-item[data-session-id="s1"] .session-row');
      const title = row.querySelector('.session-title').getBoundingClientRect();
      const children = [...row.children].map(el => el.getBoundingClientRect());
      return {
        noOverlap: b.bottom <= t.top + 1 || t.bottom <= b.top + 1 || b.right <= t.left + 1,
        headerInside: b.left >= 0 && b.right <= innerWidth && t.left >= 0 && t.right <= innerWidth,
        titleWidth: title.width,
        rowInside: children.every(r => r.left >= row.getBoundingClientRect().left - 1
          && r.right <= row.getBoundingClientRect().right + 1),
        pageInside: document.documentElement.scrollWidth <= innerWidth,
      };
    });

    for (const theme of ['dark', 'light']) {
      for (const [width, height] of [[320, 568], [360, 740], [390, 844], [430, 932], [844, 390]]) {
        await fetch(origin + '/mock/reset', { method: 'POST', body: '{}' });
        const context = await browser.createBrowserContext();
        try {
          const page = await context.newPage();
          page.setDefaultTimeout(8000);
          page.on('pageerror', e => errors.push(e.message));
          await page.setViewport({ width, height, isMobile: true, hasTouch: true });
          await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
          await page.waitForSelector('.session-item[data-session-id="s1"]');
          await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
          const initial = await listLayout(page);
          assert.ok(initial.noOverlap && initial.headerInside && initial.rowInside && initial.pageInside, 'List fits ' + width + ' ' + theme);
          assert.ok(initial.titleWidth >= 59, 'Title remains readable ' + width + ' ' + theme);
          assert.equal(await page.$eval('.session-item[data-session-id="s1"] .session-preview .busy-count', el => el.textContent), '代回 1');
          await shot(page, width + '-' + theme + '-list');
          // Crowded header: large unread count, disconnect notice, MCP and quota.
          await page.evaluate(() => {
            document.getElementById('turn-badge').textContent = '999 个会话等你';
            document.getElementById('bridge-chip').hidden = false;
            document.getElementById('conn-inline').classList.add('show');
            const quota = document.getElementById('quota-bar');
            quota.hidden = false;
            quota.innerHTML = '<button class="quota-icon" aria-label="用量">◔</button>';
            const flag = document.querySelector('.session-item[data-session-id="s1"] .wait-flag');
            flag.textContent = 'Waiting for user approval with a very long status';
          });
          const crowded = await listLayout(page);
          assert.ok(crowded.noOverlap && crowded.headerInside && crowded.rowInside && crowded.titleWidth >= 59,
            'Crowded header and long status fit ' + width + ' ' + theme);
          await shot(page, width + '-' + theme + '-crowded');
          await tap(page, '.session-item[data-session-id="s1"]');
          await page.waitForSelector('#chat-screen:not([hidden])');
          await tap(page, '#busy-btn');
          await tap(page, '#busy-sheet [data-minutes="0"]');
          await page.waitForFunction(() => !document.getElementById('busy-off').hidden);
          await page.waitForFunction(() => document.getElementById('toast').hidden);
          await page.setViewport({ width, height: Math.min(height, 420), isMobile: true, hasTouch: true });
          await page.waitForFunction(h => document.getElementById('app').clientHeight <= h, {}, Math.min(height, 420));
          await scroll(page, '.busy-body', -1);
          await page.waitForFunction(() => document.querySelector('.busy-body').scrollTop > 0).catch(async error => {
            console.error('Busy scroll diagnostics', await page.$eval('.busy-body', el => ({
              scrollTop: el.scrollTop, clientHeight: el.clientHeight, scrollHeight: el.scrollHeight,
              overflow: getComputedStyle(el).overflowY, rect: el.getBoundingClientRect().toJSON(),
            })));
            await shot(page, 'busy-scroll-failure');
            throw error;
          });
          assert.ok(await reachable(page, '#busy-off'), 'Busy off reachable after touch scroll ' + width + ' ' + theme);
          assert.ok(await reachable(page, '#busy-close'), 'Busy close stays visible');
          assert.ok(await reachable(page, '#busy-note'), 'Busy note reachable');
          assert.equal(await page.$eval('#busy-off', el => Math.round(el.getBoundingClientRect().height)), 32, 'Controls are not squeezed');
          await shot(page, width + '-' + theme + '-busy-short');
          await tap(page, '#busy-off');
          await page.waitForFunction(() => document.getElementById('busy-off').hidden);
          results.push({ width, height, theme, titleWidth: initial.titleWidth, touchScroll: true });
        } finally { await context.close(); }
      }
    }

    for (const [width, height] of [[320, 568], [390, 420], [844, 390]]) {
      const context = await browser.createBrowserContext();
      try {
        const page = await context.newPage();
        page.setDefaultTimeout(8000);
        page.on('pageerror', e => errors.push(e.message));
        await page.setViewport({ width, height, isMobile: true, hasTouch: true });
        await page.setRequestInterception(true);
        page.on('request', request => {
          if (new URL(request.url()).pathname === '/_account/captcha') {
            return request.respond({ contentType: 'application/json', body: JSON.stringify({
              id: 'layout-fixture', svg: '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="48"><text x="8" y="28">1234</text></svg>',
            }) });
          }
          return request.continue();
        });
        await page.goto(origin, { waitUntil: 'domcontentloaded' });
        await page.waitForSelector('#pair-screen:not([hidden])');
        await tap(page, '#account-to-forgot');
        await page.waitForFunction(() => !document.getElementById('account-forgot').hidden);
        const titleTop = await page.$eval('#account-title', el => el.getBoundingClientRect().top);
        assert.ok(titleTop >= 0, 'Account header starts inside viewport ' + width);
        for (let attempt = 0; attempt < 4; attempt++) {
          const atEnd = await page.$eval('#pair-screen', el => el.scrollTop + el.clientHeight >= el.scrollHeight - 2);
          if (atEnd) break;
          await scroll(page, '#pair-screen', -1);
        }
        await page.waitForFunction(() => {
          const el = document.getElementById('pair-screen');
          return el.scrollTop > 0 && el.scrollTop + el.clientHeight >= el.scrollHeight - 2;
        });
        assert.ok(await reachable(page, '#account-forgot button[type="submit"]'), 'Reset password button reachable ' + width);
        assert.ok(await reachable(page, '#account-to-login'), 'Return to login reachable ' + width);
        await shot(page, width + 'x' + height + '-forgot-bottom');
        await tap(page, '#account-to-login');
        await page.waitForFunction(() => !document.getElementById('account-login').hidden);
        await page.focus('#account-login-email');
        assert.ok(await reachable(page, '#account-login-email'), 'Login input reachable after switching back ' + width);
      } finally { await context.close(); }
    }
    assert.deepEqual(errors, [], 'No page errors');
    if (out) fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ results, errors }, null, 2));
    console.log('Mobile layout passed: 10 size/theme cases, readable titles, crowded headers, touch-scrolled busy controls, 3 account viewports, return to login.');
  } finally {
    if (browser) await browser.close();
    mock.kill();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
