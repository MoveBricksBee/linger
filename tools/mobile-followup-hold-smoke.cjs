// Real touch regression against the phone assets and an isolated local backend.
// node tools/mobile-followup-hold-smoke.cjs [screenshot-directory]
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
  const results = [], errors = [], replies = [];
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
    const post = (route, body = {}) => fetch(origin + route, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    }).then(r => r.json());
    browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
      headless: true, args: ['--no-first-run', '--disable-gpu', '--disable-features=OverscrollHistoryNavigation'] });
    let context, page, cdp;
    const reset = async () => {
      // Each case closes its SSE sockets instead of accumulating connections across reloads.
      if (context) await context.close();
      context = await browser.createBrowserContext();
      page = await context.newPage();
      page.setDefaultTimeout(8000);
      page.on('pageerror', e => errors.push(e.message));
      page.on('request', req => {
        if (new URL(req.url()).pathname === '/api/reply' && req.method() === 'POST') replies.push(JSON.parse(req.postData()));
      });
      await page.evaluateOnNewDocument(() => {
        if (window !== window.top || location.protocol !== 'http:') return;
        localStorage.setItem('linger.mobile.clientEngine.v1', 'cursor');
        window.__stateFrames = 0;
        const ES = window.EventSource;
        window.EventSource = class extends ES {
          constructor(...args) { super(...args); this.addEventListener('state', () => window.__stateFrames++); }
        };
      });
      await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
      cdp = await page.createCDPSession();
      await post('/mock/reset');
      await page.goto(origin + '/#k=mock', { waitUntil: 'domcontentloaded', timeout: 15000 });
      await page.waitForSelector('.session-item[data-session-id="s1"]');
      await page.$eval('.session-item[data-session-id="s1"]', el => el.click());
      await page.waitForSelector('#followups:not([hidden]) .followup', { visible: true });
      replies.length = 0;
    };
    const point = (index = 0) => page.$$eval('#followups .followup', (chips, index) => {
      const el = chips[index];
      el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      window.__pressedChip = el;
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2, id: 1 };
    }, index);
    const start = async (index = 0) => {
      const p = await point(index);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [p] });
      return p;
    };
    const end = (type = 'touchEnd') => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: [] });
    const value = () => page.$eval('#input', el => el.value);
    const setValue = text => page.$eval('#input', (el, text) => {
      el.value = text; el.dispatchEvent(new Event('input', { bubbles: true }));
    }, text);
    const noSend = () => assert.equal(replies.length, 0, 'gesture must not submit a reply');
    const held = () => page.waitForFunction(() => window.__pressedChip.classList.contains('is-held'));
    const submit = action => Promise.all([
      page.waitForRequest(req => new URL(req.url()).pathname === '/api/reply' && req.method() === 'POST'),
      action(),
    ]);

    await reset();
    const text = await page.$eval('.followup', el => el.textContent);
    await setValue('已有草稿');
    assert.match(await page.$eval('.followup', el => el.getAttribute('aria-label')), /^发送/);
    assert.equal(await page.$eval('.followup-mark', el => getComputedStyle(el).display), 'none');
    await page.tap('#followup-edit');
    assert.match(await page.$eval('.followup', el => el.getAttribute('aria-label')), /^填入草稿/);
    assert.deepEqual(await page.$eval('.followup-mark', el => ({ display: getComputedStyle(el).display,
      content: getComputedStyle(el, '::before').content })), { display: 'block', content: '"+"' });
    await page.tap('.followup');
    assert.equal(await value(), '已有草稿\n' + text);
    noSend();
    await page.tap('#followup-edit');
    assert.match(await page.$eval('.followup', el => el.getAttribute('aria-label')), /^发送/);
    await setValue('');
    await start();
    await pause(180);
    const progress = await page.$eval('.followup', el => new DOMMatrix(getComputedStyle(el, '::before').transform).a);
    assert.ok(progress > 0 && progress < 1, 'touch hold shows partial progress');
    if (out) await page.screenshot({ path: path.join(out, 'long-hold-progress.png') });
    const n = await page.evaluate(() => window.__stateFrames);
    await post('/mock/connection');
    await page.waitForFunction(n => window.__stateFrames > n, {}, n);
    assert.ok(await page.evaluate(() => window.__pressedChip === document.querySelector('.followup')),
      'unchanged SSE update must preserve the touched button');
    await held();
    noSend();
    await end();
    await page.waitForFunction(text => document.getElementById('input').value === text, {}, text);
    assert.deepEqual(await page.$eval('#input', el => ({ focused: document.activeElement === el,
      end: el.selectionEnd, length: el.value.length })), { focused: true, end: text.length, length: text.length });
    assert.equal(await page.$eval('#send-btn', el => el.disabled), false, 'filled draft enables send');
    assert.ok(await page.$eval('#input', el => el.closest('.composer-box').getAnimations()
      .some(animation => animation.constructor === Animation)),
      'filled composer plays completion feedback');
    assert.ok(await page.$eval('#followups', el => !el.hidden), 'filling keeps recommendations visible');
    await page.evaluate(() => window.__pressedChip.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 })));
    await pause(150);
    noSend();
    results.push('long hold fills and focuses draft across SSE; release/compatibility click never sends');
    if (out) await page.screenshot({ path: path.join(out, 'long-hold-filled.png') });
    await page.$eval('#back-btn', el => el.click());
    await page.$eval('#status-filter [data-status="all"]', el => el.click());
    await page.$$eval('#session-list .group-head.collapsed', heads => heads.forEach(el => el.click()));
    await page.waitForSelector('.session-item[data-session-id="s3"]');
    await page.$eval('.session-item[data-session-id="s3"]', el => el.click());
    assert.equal(await value(), '', 'draft is isolated from other sessions');
    await page.$eval('#back-btn', el => el.click());
    await page.$eval('#status-filter [data-status="all"]', el => el.click());
    await page.$$eval('#session-list .group-head.collapsed', heads => heads.forEach(el => el.click()));
    await page.waitForSelector('.session-item[data-session-id="s1"]');
    await page.$eval('.session-item[data-session-id="s1"]', el => el.click());
    assert.equal(await value(), text, 'filled draft survives leaving and reopening its session');
    await setValue(text + '\n补充检查');
    await submit(() => page.tap('#send-btn'));
    await page.waitForFunction(() => document.querySelectorAll('.msg-user').length >= 3);
    assert.equal(replies.length, 1);
    assert.equal(replies[0].text, text + '\n补充检查');
    results.push('filled draft stays in its session and edited text sends exactly once via Send');

    await reset();
    await setValue('已有草稿');
    await start(); await held(); await end();
    assert.equal(await value(), '已有草稿\n' + text, 'hold preserves existing text');
    noSend();
    results.push('hold appends on a new line without overwriting existing text');

    for (const [width, height, keyboardHeight, top] of [
      [390, 844, 420, 0], [390, 844, 320, 36], [320, 568, 320, 0], [844, 390, 390, 0],
    ]) {
      await reset();
      await page.setViewport({ width, height, isMobile: true, hasTouch: true });
      const texts = await page.$$eval('#followups .followup', chips => chips.map(el => el.textContent));
      assert.ok(texts.length >= 3, 'fixture supplies several recommendations');
      await start(); await held(); await end();
      // Headless touch does not open a software keyboard. Match its visual viewport
      // after the first hold focuses the input, including Safari's offset viewport.
      await page.evaluate(({ height, top }) => {
        Object.defineProperty(visualViewport, 'height', { configurable: true, get: () => height });
        Object.defineProperty(visualViewport, 'offsetTop', { configurable: true, get: () => top });
        lingerFitViewport(); visualViewport.dispatchEvent(new Event('resize'));
      }, { height: keyboardHeight, top });
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      const reachable = async selector => page.$eval(selector, el => {
        const r = el.getBoundingClientRect(), vv = visualViewport;
        const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
        return !el.closest('[hidden]') && r.width > 0 && r.height > 0
          && r.top >= vv.offsetTop - 1 && r.bottom <= vv.offsetTop + vv.height + 1
          && !!hit && (el === hit || el.contains(hit));
      });
      if (out) await page.screenshot({ path: path.join(out, `keyboard-first-hold-${width}-${keyboardHeight}-${top}.png`) });
      assert.ok(await reachable('#followups'), 'keyboard must not hide recommendations after filling a draft');
      assert.ok(await reachable('#input') && await reachable('#send-btn'), 'input and send remain reachable beside recommendations');
      for (let index = 1; index < texts.length; index++) {
        await point(index);
        assert.ok(await reachable(`#followups .followup:nth-child(${index + 1})`), 'next recommendation is visibly touchable');
        await start(index); await held(); await end();
        assert.equal(await value(), texts.slice(0, index + 1).join('\n'), 'successive holds append every chosen command');
        noSend();
      }
      const n = await page.evaluate(() => window.__stateFrames);
      await post('/mock/connection');
      await page.waitForFunction(n => window.__stateFrames > n, {}, n);
      assert.ok(await reachable('#followups'), 'state refresh retains recommendations while keyboard and draft are present');
      assert.deepEqual(await page.$$eval('#followups .followup', chips => chips.map(el => el.textContent)), texts);
      if (out) await page.screenshot({ path: path.join(out, `keyboard-multiple-holds-${width}-${keyboardHeight}-${top}.png`) });
      await submit(() => page.tap('#send-btn'));
      await page.waitForFunction(() => document.querySelectorAll('.msg-user').length >= 3);
      assert.equal(replies.length, 1);
      assert.equal(replies[0].text, texts.join('\n'), 'send submits the combined commands exactly once');
      assert.ok(await page.$eval('#followups', el => el.hidden || !el.children.length), 'recommendations close after actual submission');
      results.push(`multiple holds with ${width}x${height} / keyboard ${keyboardHeight}+${top} retain all recommendations and send combined draft once`);
    }

    await reset();
    const p = await start();
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ ...p, x: p.x - 65 }] });
    await pause(600); await end();
    assert.equal(await value(), ''); noSend();
    results.push('horizontal scrolling cancels the hold and never fills or sends');

    await reset();
    await start(); await held(); await end('touchCancel');
    assert.equal(await value(), ''); noSend();
    results.push('cancelled long hold leaves the draft untouched');
    const tapPoint = await point();
    await submit(() => page.touchscreen.tap(tapPoint.x, tapPoint.y));
    await page.waitForFunction(() => document.querySelectorAll('.msg-user').length >= 3);
    assert.equal(replies.length, 1);
    assert.equal(replies[0].text, text);
    results.push('next short tap still submits the recommendation exactly once');

    await reset();
    const multi = await start();
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [multi, { ...multi, id: 2, x: multi.x + 30 }] });
    await pause(600); await end();
    assert.equal(await value(), ''); noSend();
    results.push('multi-touch never fills or submits a recommendation');

    await reset();
    await start();
    await page.$eval('#back-btn', el => el.click());
    await pause(600); await end();
    assert.equal(await value(), ''); noSend();
    results.push('leaving the conversation while holding cannot fill or send into another view');

    await reset();
    assert.equal(await page.$eval('.followup', el => el.dispatchEvent(new Event('contextmenu', { bubbles: true, cancelable: true }))), false);
    assert.equal(await page.$eval('.followup', el => getComputedStyle(el).userSelect), 'none');
    await page.focus('.followup');
    await submit(() => page.keyboard.press('Enter'));
    await page.waitForFunction(() => document.querySelectorAll('.msg-user').length >= 3);
    assert.equal(replies.length, 1);
    results.push('native selection menu is suppressed; keyboard activation still sends');

    await reset();
    await page.emulateMediaFeatures([{ name: 'prefers-reduced-motion', value: 'reduce' }]);
    await start();
    assert.equal(await page.$eval('.followup', el => getComputedStyle(el, '::before').animationName), 'none');
    await held(); await end();
    assert.equal(await value(), text);
    assert.equal(await page.$eval('#input', el => el.closest('.composer-box').getAnimations()
      .filter(animation => animation.constructor === Animation).length), 0);
    noSend();
    results.push('reduced motion fills normally without progress or completion animation');
    assert.deepEqual(errors, []);
    if (out) fs.writeFileSync(path.join(out, 'results.json'), JSON.stringify({ ok: true, results, errors }, null, 2));
    console.log(JSON.stringify({ ok: true, results }, null, 2));
  } finally {
    if (browser) await browser.close();
    mock.kill();
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
