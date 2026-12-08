// Exercise the collapsed Vue sidebar with the shipped React rail and stubbed IPC.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(os.tmpdir(), 'linger-mobile-probe/node_modules/puppeteer-core'));
const source = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const fixture = source.slice(0, source.indexOf('(async () =>'))
  .replace(/^const puppeteer =.*$/m, '');
const { server } = new Function('require', '__dirname', fixture + '\nreturn {server};')(require, __dirname);
const rail = '.linger-ui-sidebar-mini';
const item = id => `${rail} [data-session-id="${id}"]`;
const card = '[data-slot="preview-rail-card"]';

(async () => {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  let browser;
  try {
    browser = await puppeteer.launch({
      executablePath: process.env.CHROME_PATH || (process.platform === 'win32'
        ? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe'
        : '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'),
      headless: true,
    });
    const page = await browser.newPage();
    const errors = [];
    page.setDefaultTimeout(10000);
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport({ width: 800, height: 600 });
    await page.goto('http://127.0.0.1:' + server.address().port, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[aria-label="收起会话侧栏"]');
    await page.click('[aria-label="收起会话侧栏"]');
    const active = item('chatgpt-scroll');
    await page.waitForSelector(active);
    await page.waitForFunction(() => {
      const sidebar = document.querySelector('.linger-ui-sidebar.collapsed')?.getBoundingClientRect();
      const account = document.querySelector('#linger-account-entry')?.getBoundingClientRect();
      return sidebar?.width <= 44 && account?.left >= sidebar.left && account.right <= sidebar.right &&
        innerHeight - account.bottom === 14;
    });
    assert.ok(await page.$eval(active, (el, selector) => {
      const row = el.getBoundingClientRect();
      const list = document.querySelector(selector).getBoundingClientRect();
      return Math.abs((row.top + row.bottom) / 2 - (list.top + list.bottom) / 2) < 1;
    }, rail), 'A short rail is vertically centered');
    await page.evaluate(() => {
      const state = window.__responses.get_state;
      const original = state.sessions[0];
      for (let i = 1; i <= 40; i++) {
        state.sessions.push({ ...original, id: 'rail-' + i, title: 'Rail session ' + i, messages: [] });
      }
      state.waitSnapshot.sessionRuntimeStatuses['rail-1'] = { status: 'waitingUser' };
      window.__emitState();
    });
    await page.waitForSelector(item('rail-1'));
    assert.equal(await page.$eval(active, el => el.getAttribute('aria-current')), 'location');
    assert.equal(await page.$(active + ' [data-status]'), null, 'The current session shows only its highlighted tick');
    assert.equal(await page.$(item('rail-1') + ' [data-status]'), null, 'Online alone does not show a dot');
    assert.equal(await page.$$eval(rail + ' [data-slot="preview-rail-tick"]', ticks => ticks.length), 41);
    assert.equal(await page.$eval(active, el => el.getBoundingClientRect().height), 14);
    const tick = ' [data-slot="preview-rail-tick"]';
    const idleSize = await page.$eval(item('rail-1') + tick, el => {
      const { width, height } = el.getBoundingClientRect();
      return { width, height };
    });
    assert.equal(idleSize.width, 6);
    assert.ok(idleSize.height > 0);
    await page.hover(item('rail-3'));
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('Rail session 3'), {}, card);
    await page.waitForFunction(selector => {
      const width = document.querySelector(selector)?.getBoundingClientRect().width;
      return Math.abs(width - 24) < 0.1;
    }, {}, item('rail-3') + tick);
    assert.deepEqual(await page.$eval(active + tick, (el, hoveredTick) => {
      const { width, height } = el.getBoundingClientRect();
      const color = getComputedStyle(el).backgroundColor;
      return { width, height, distinctColor: color !== getComputedStyle(document.querySelector(hoveredTick)).backgroundColor };
    }, item('rail-3') + tick), { ...idleSize, distinctColor: true }, 'Active tick keeps its size and color during hover');

    await page.hover(active);
    await page.waitForSelector(card, { visible: true });
    assert.equal(await page.$eval(card + ' [data-slot="preview-rail-title"]', el => el.textContent), 'scroll chat');
    const bounds = await page.$eval(card, (el, selector) => {
      const r = el.getBoundingClientRect();
      const sidebar = document.querySelector(selector).getBoundingClientRect();
      return { x: r.x, y: r.y, right: r.right, bottom: r.bottom, sidebarRight: sidebar.right, width: innerWidth, height: innerHeight };
    }, rail);
    assert.ok(bounds.x >= bounds.sidebarRight && bounds.right <= bounds.width);
    assert.ok(bounds.y >= 0 && bounds.bottom <= bounds.height);
    await page.mouse.move(300, 100);
    await page.waitForSelector(card, { hidden: true });

    await page.click(item('rail-1'));
    await page.waitForFunction(selector => document.querySelector(selector)?.getAttribute('aria-current') === 'location', {}, item('rail-1'));
    assert.equal(await page.$eval(card + ' [data-slot="preview-rail-title"]', el => el.textContent), 'Rail session 1');
    assert.ok(await page.evaluate(() => window.__calls.some(([cmd, payload]) => cmd === 'set_active_session' && payload.id === 'rail-1')));
    assert.equal(await page.$eval(active, el => el.hasAttribute('aria-current')), false);
    await page.waitForSelector(active + ' [data-status="replying"]');

    // Keyboard focus should show the new row even when the mouse stays on the old one.
    await page.keyboard.press('Tab');
    await page.waitForFunction(selector =>
      document.querySelector(selector + ' [data-slot="preview-rail-title"]')?.textContent === 'Rail session 2', {}, card);
    await page.keyboard.press('Escape');
    await page.waitForSelector(card, { hidden: true });
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => window.__responses.get_state.activeSessionId === 'rail-2');

    await page.$eval(rail, el => el.scrollTop = el.scrollHeight);
    assert.ok(await page.$eval(rail, el => el.scrollTop > 0));
    await page.hover(item('rail-40'));
    await page.waitForFunction(selector => document.querySelector(selector)?.textContent.includes('Rail session 40'), {}, card);
    assert.ok(await page.$eval(item('rail-40'), el => {
      const account = document.querySelector('#linger-account-entry');
      return !!account && el.getBoundingClientRect().bottom <= account.getBoundingClientRect().top;
    }), 'The last row clears the account trigger');

    await page.click('[aria-label="展开会话侧栏"]');
    await page.waitForSelector(rail, { hidden: true });
    assert.equal(await page.$(card), null);
    assert.ok(await page.$('.linger-ui-sidebar__list'));
    assert.deepEqual(errors, []);
    console.log('PASS: collapsed rail, real session selection, keyboard preview, long-list scroll and expanded sidebar');
  } finally {
    await browser?.close();
    await new Promise(resolve => server.close(resolve));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
