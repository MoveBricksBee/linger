// Real touch regression: direction locking, native vertical scroll and SSE during snap animation.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const out = process.argv[2] && path.resolve(process.argv[2]);
if (out) fs.mkdirSync(out, { recursive: true });

(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname, 'mobile-ui-mock.cjs')], {
    env: { ...process.env, LINGER_MOBILE_MOCK_PORT: '0' }, windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve, reject) => {
      let log = '';
      const timer = setTimeout(() => reject(Error('Mock did not start: ' + log)), 10000);
      mock.once('error', reject);
      mock.once('exit', code => reject(Error('Mock exited: ' + code + ' ' + log)));
      mock.stderr.on('data', b => { log += b; });
      mock.stdout.on('data', b => {
        log += b;
        const match = log.match(/http:\/\/127\.0\.0\.1:\d+/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
    });
    const post = route => fetch(origin + route, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}',
    }).then(r => r.json());
    await post('/mock/bulk');
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-features=OverscrollHistoryNavigation'] });
    const page = await browser.newPage(), errors = [], results = [];
    page.setDefaultTimeout(8000);
    page.on('pageerror', e => errors.push(e.message));
    await page.evaluateOnNewDocument(() => {
      if (window !== window.top || location.protocol !== 'http:') return;
      localStorage.setItem('linger.mobile.clientEngine.v1', 'cursor');
      window.__frames = 0;
      const ES = window.EventSource;
      window.EventSource = class extends ES {
        constructor(...args) { super(...args); this.addEventListener('state', () => window.__frames++); }
      };
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
    await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.swipe-wrap');
    const cdp = await page.createCDPSession();
    const state = () => page.evaluate(() => {
      const el = window.__swipeNode;
      return { connected: el.isConnected, open: el.classList.contains('open'),
        dragging: el.classList.contains('dragging'), settling: el.classList.contains('settling'),
        x: new DOMMatrix(getComputedStyle(el.firstElementChild).transform).m41,
        scroll: document.getElementById('session-list').scrollTop,
        opens: document.querySelectorAll('#session-list .open').length,
        chatHidden: document.getElementById('chat-screen').hidden };
    });
    const begin = async () => {
      const p = await page.evaluate(() => {
        const list = document.getElementById('session-list'), box = list.getBoundingClientRect();
        const el = [...list.querySelectorAll('.swipe-wrap')].find(el => {
          const r = el.getBoundingClientRect(); return r.top > box.top + 55 && r.bottom < box.bottom - 20;
        });
        if (!el) throw Error('No visible row');
        window.__swipeNode = el;
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width * .8, y: r.top + r.height / 2, scroll: list.scrollTop };
      });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: p.x, y: p.y }] });
      return p;
    };
    const move = async (p, dx, dy) => {
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: p.x + dx, y: p.y + dy }] });
      await pause(18);
    };
    const end = type => cdp.send('Input.dispatchTouchEvent', { type: type || 'touchEnd', touchPoints: [] });
    const sync = async () => {
      const n = await page.evaluate(() => window.__frames);
      await post('/mock/connection');
      await page.waitForFunction(n => window.__frames > n, {}, n);
    };
    const shot = async name => { if (out) await page.screenshot({ path: path.join(out, name + '.png') }); };
    const checkGap = async () => {
      await page.$eval('#session-list', el => { el.scrollTop = 0; });
      const gap = await page.evaluate(() => ({
        outer: document.querySelector('#session-list > .group-head').getBoundingClientRect().top
          - document.getElementById('status-filter').getBoundingClientRect().bottom,
        padding: parseFloat(getComputedStyle(document.getElementById('status-filter')).paddingBottom),
      }));
      assert.ok(gap.outer >= 0 && gap.outer <= 8 && gap.padding >= 0 && gap.padding <= 4,
        'First project stays close to the status filters: ' + JSON.stringify(gap));
    };
    await checkGap();
    await shot('list-no-top-gap');
    await page.$eval('#session-list', el => { el.scrollTop = 170; });
    await pause(60);
    let p = await begin();
    for (const [dx, dy] of [[-9, -8], [-24, -10], [-55, -32], [-90, -70], [-120, -105]]) {
      await move(p, dx, dy);
      assert.ok(Math.abs((await state()).scroll - p.scroll) < 1, 'Horizontal arc must not scroll the list');
    }
    await sync();
    assert.ok((await state()).connected, 'SSE does not replace a dragging row');
    await end();
    const start = await state();
    assert.ok(start.open && start.settling && start.x > -160 && start.x <= -120, 'Release animates from the finger position');
    await sync();
    const during = await state();
    assert.ok(during.connected && during.settling, 'SSE does not replace a settling row');
    await pause(310);
    const opened = await page.$eval('.swipe-wrap.open', el => new DOMMatrix(getComputedStyle(el.firstElementChild).transform).m41);
    assert.equal(opened, -160);
    results.push({ horizontalArc: true, start, during, opened });
    await shot('row-open');

    // Grab the actual open row, then close it with a right swipe.
    p = await page.$eval('.swipe-wrap.open', el => {
      window.__swipeNode = el; const r = el.getBoundingClientRect(); return { x: r.left + 90, y: r.top + r.height / 2 };
    });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [p] });
    await move(p, 35, 2); await move(p, 110, 5); await end();
    await pause(310);
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Right swipe closes');

    p = await begin();
    await move(p, -30, 1); await move(p, -92, 2); await end();
    p = await page.evaluate(() => {
      const r = window.__swipeNode.getBoundingClientRect(); return { x: r.left + 90, y: r.top + r.height / 2 };
    });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [p] });
    const heldX = await page.evaluate(() => {
      const item = window.__swipeNode.firstElementChild;
      for (const animation of item.getAnimations()) { animation.pause(); animation.currentTime = 10; }
      return new DOMMatrix(getComputedStyle(item).transform).m41;
    });
    await move(p, 20, 1);
    assert.ok(Math.abs((await state()).x - (heldX + 20)) < 2, 'Reverse drag grabs the current animated position without a jump');
    await move(p, 115, 3); await end(); await pause(310);
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Rapid reverse drag closes');
    results.push({ reverseAnimationGrab: true, heldX });

    p = await begin();
    await move(p, -12, 1); await move(p, -28, 3); await end(); await pause(310);
    assert.equal((await state()).x, 0, 'Short swipe returns smoothly');
    assert.ok((await state()).chatHidden, 'Dragging does not open the conversation');
    p = await begin();
    await move(p, -60, 2); await move(p, -110, 5); await end('touchCancel'); await pause(80);
    assert.ok(!(await state()).dragging && !(await state()).open, 'Cancelled gesture cleans up');
    await sync();
    assert.equal((await state()).connected, false, 'Cancelled gesture releases deferred rendering');

    // Native scroll is observed in a real overflow container, not synthetic PointerEvents.
    p = await begin();
    await move(p, -2, -22); await move(p, -5, -65); await move(p, -9, -125); await end();
    await pause(300);
    const vertical = await page.$eval('#session-list', el => el.scrollTop);
    assert.ok(vertical > p.scroll + 40, 'Vertical touch retains native scrolling');
    assert.equal(await page.$('.swipe-wrap.open'), null, 'Vertical touch never opens a row');
    results.push({ verticalStart: p.scroll, verticalEnd: vertical });

    for (const [width, height, theme] of [[320, 568, 'light'], [844, 390, 'dark']]) {
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      await page.evaluate(theme => { document.documentElement.dataset.theme = theme; }, theme);
      await pause(100); await checkGap(); await shot('gap-' + width + '-' + theme);
    }
    assert.deepEqual(errors, [], 'No page errors');
    if (out) fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ results, errors }, null, 2));
    console.log('Mobile row swipe passed: diagonal locking without vertical scroll, native vertical scroll, smooth settle across SSE, rapid reverse, right/short/cancel, click suppression, no top gap at 320/390/844px.');
  } finally {
    if (browser) await browser.close();
    mock.kill();
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
