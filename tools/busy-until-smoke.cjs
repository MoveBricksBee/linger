// 自动回复定时倒计时：手机走 mock，桌面把 linger-busy-auto.js 装进一个空页。
'use strict';
const path = require('path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe', 'node_modules', 'puppeteer-core'));

(async () => {
  const browser = await puppeteer.launch({
    executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    headless: 'new',
    args: ['--no-first-run', '--disable-gpu'],
  });
  const page = await browser.newPage();
  await page.setViewport({ width: 390, height: 844, deviceScaleFactor: 2, isMobile: true, hasTouch: false });
  const fail = (label, detail) => {
    console.error('FAIL', label, detail === undefined ? '' : JSON.stringify(detail));
    throw new Error(label);
  };
  const check = (cond, label, detail) => {
    console.log((cond ? 'ok   ' : 'FAIL ') + label + (detail === undefined ? '' : ' = ' + JSON.stringify(detail)));
    if (!cond) fail(label, detail);
  };

  const reset = await fetch('http://127.0.0.1:8931/mock/reset', { method: 'POST', body: '{}' });
  if (!reset.ok) throw new Error('mock reset ' + reset.status);
  await page.goto('http://127.0.0.1:8931/#k=mock', { waitUntil: 'networkidle2', timeout: 15000 });
  await page.waitForSelector('.session-item', { timeout: 8000 });
  await page.click('.session-item[data-session-id="s1"]');
  await page.waitForSelector('#chat-screen:not([hidden])', { timeout: 3000 });
  await page.click('#busy-btn');
  await page.waitForSelector('#busy-sheet:not([hidden])', { timeout: 2000 });
  await page.evaluate(() => {
    const el = [...document.querySelectorAll('#busy-sheet [data-minutes]')].find((node) => node.textContent === '30 分钟');
    el.click();
  });
  await page.waitForFunction(() => {
    const el = document.getElementById('busy-status');
    return el && /还剩/.test(el.textContent) && /结束/.test(el.textContent);
  }, { timeout: 2000 });
  const phone = await page.evaluate(() => ({
    status: document.getElementById('busy-status').textContent,
    btn: document.getElementById('busy-btn').textContent.trim(),
    badge: document.querySelector('.session-item[data-session-id="s1"] .busy-count').textContent,
  }));
  check(/还剩 \d+ 分/.test(phone.status) && /结束/.test(phone.status), '手机弹层有剩余时间和结束时刻', phone.status);
  check(/^自动回复 \d+:\d{2}$/.test(phone.btn), '手机顶栏倒计时', phone.btn);
  check(/自动回复 \d+:\d{2}/.test(phone.badge), '手机列表倒计时', phone.badge);
  const first = phone.btn;
  await page.waitForFunction((prev) => document.getElementById('busy-btn').textContent.trim() !== prev, { timeout: 4000 }, first);
  const second = await page.$eval('#busy-btn', (el) => el.textContent.trim());
  check(second !== first && /^自动回复 \d+:\d{2}$/.test(second), '手机倒计时往下走', { first, second });
  await page.evaluate(() => {
    const el = [...document.querySelectorAll('#busy-sheet [data-minutes]')].find((node) => node.textContent === '直到关掉');
    el.click();
  });
  await page.waitForFunction(() => document.getElementById('busy-status').textContent.indexOf('直到关掉') >= 0, { timeout: 2000 });
  const manual = await page.evaluate(() => ({
    status: document.getElementById('busy-status').textContent,
    btn: document.getElementById('busy-btn').textContent.trim(),
  }));
  check(manual.status.indexOf('还剩') < 0 && manual.btn === '自动回复', '直到关掉没有结束倒计时', manual);

  const desk = await browser.newPage();
  await desk.setViewport({ width: 1100, height: 800 });
  await desk.setContent(`<!DOCTYPE html><html><body>
    <div class="linger-ui-composer__toolbar">
      <button type="button" class="linger-ui-toolbar-btn linger-ui-toolbar-btn--text">
        <span class="linger-ui-toolbar-btn__label">自动回复</span>
      </button>
    </div>
  </body></html>`, { waitUntil: 'domcontentloaded' });
  await desk.evaluate(() => {
    const until = Date.now() + 90 * 1000;
    window.__TAURI_INTERNALS__ = {
      invoke(name) {
        if (name === 'linger_busy_auto_snapshot') {
          return Promise.resolve({
            busyAutoPending: [],
            busyAuto: {
              enabled: false,
              sessions: { s: { enabled: true, untilMs: until, minutes: 30, note: '在忙', delayMs: 2000 } },
            },
            activeSessionId: 's',
            marks: [],
          });
        }
        return Promise.resolve({ enabled: true, sessions: { s: { enabled: true, untilMs: until, minutes: 30, note: '在忙', delayMs: 2000 } }, pending: [] });
      },
    };
  });
  await desk.addScriptTag({ path: path.join(__dirname, '..', 'frontend', 'assets', 'linger-busy-auto.js') });
  await desk.waitForFunction(() => document.documentElement.getAttribute('data-linger-busy-until') === '1', { timeout: 2000 });
  await desk.evaluate(() => window.lingerBusyAutoOpen());
  const shown = await desk.evaluate(() => {
    const label = document.querySelector('.linger-ui-toolbar-btn__label');
    return {
      status: document.querySelector('.linger-busy-sheet__status').textContent,
      attr: document.documentElement.getAttribute('data-linger-busy-until'),
      after: getComputedStyle(label, '::after').content,
      css: getComputedStyle(label).fontSize,
    };
  });
  check(/还剩 1 分 \d+ 秒/.test(shown.status) && /结束/.test(shown.status), '桌面弹层有剩余时间和结束时刻', shown.status);
  check(shown.attr === '1' && shown.after.indexOf('自动回复') >= 0 && shown.css === '0px', '桌面按钮用倒计时盖住原字', shown);
  await desk.waitForFunction((prev) => getComputedStyle(document.querySelector('.linger-ui-toolbar-btn__label'), '::after').content !== prev, { timeout: 3000 }, shown.after);
  const nextAfter = await desk.evaluate(() => getComputedStyle(document.querySelector('.linger-ui-toolbar-btn__label'), '::after').content);
  check(nextAfter !== shown.after && nextAfter.indexOf('自动回复') >= 0, '桌面按钮倒计时往下走', { before: shown.after, after: nextAfter });

  await browser.close();
  console.log('busy-until smoke ok');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
