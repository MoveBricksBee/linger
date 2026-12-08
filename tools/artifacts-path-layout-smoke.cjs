// Standalone browser fixture; never changes the native desktop viewport.
'use strict';
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const output = path.resolve('.tmp/artifact-path-polish');
const normalPath = 'C:\\lcc\\workspace\\empty\\linger\\.tmp\\mobile-status-polish\\desktop\\after-indigoCyan.png';
const popupSelector = '.linger-artifact-path-popup';
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));

(async () => {
  fs.mkdirSync(output, { recursive: true });
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const results = [];
  try {
    for (const fixture of [
      { name: 'desktop', width: 1280, height: 720, left: 54, top: 70, bubbleWidth: 500 },
      { name: 'right-edge', width: 1000, height: 600, left: 610, top: 470, bubbleWidth: 370 },
      { name: 'narrow', width: 320, height: 540, left: 16, top: 150, bubbleWidth: 288 },
      { name: 'long-light', width: 960, height: 640, left: 80, top: 200, bubbleWidth: 320, long: true, theme: 'light' },
    ]) {
      const page = await browser.newPage();
      await page.setViewport({ width: fixture.width, height: fixture.height });
      await page.setRequestInterception(true);
      page.on('request', request => request.respond({ status: 200, contentType: 'text/html', body: '<html></html>' }));
      await page.goto('http://localhost');
      await page.setContent(`<html data-theme="${fixture.theme || 'dark'}"><style>
        body{margin:0;background:${fixture.theme ? '#f2f3f7' : '#0d1021'};color:${fixture.theme ? '#142033' : '#edf0f8'};font:14px/1.6 system-ui}
        .linger-ui-bubble-wrap{box-sizing:border-box;position:absolute;left:${fixture.left}px;top:${fixture.top}px;width:${fixture.bubbleWidth}px;padding:16px;border-radius:12px;background:${fixture.theme ? '#fff' : '#191d30'}}
      </style><div class="linger-ui-bubble-wrap"><div class="linger-ui-bubble-body"><p>修改在 linger-sidebar.css。附图为本地预览。</p><a href="/__linger_artifacts/${'a'.repeat(64)}/test.zip">本地预览文件</a></div></div></html>`);
      const value = fixture.long ? 'C:\\项目目录\\' + '非常长的目录名称'.repeat(50) + '\\预览图片.png' : normalPath;
      await page.evaluate(value => {
        window.__TAURI_INTERNALS__ = { invoke: async cmd => { if (cmd !== 'artifact_file_path') throw Error(cmd); await new Promise(r => setTimeout(r, 40)); return value; } };
        Object.defineProperty(navigator, 'clipboard', { value: { writeText: async text => { if (window.failCopy) throw Error('clipboard denied'); window.copied = text; } }, configurable: true });
      }, value);
      await page.addStyleTag({ path: path.resolve('frontend/assets/linger-artifacts.css') });
      await page.addStyleTag({ path: path.resolve('frontend/assets/linger-interactions.css') });
      await page.addScriptTag({ path: path.resolve('frontend/assets/linger-interactions.js') });
      await page.addScriptTag({ path: path.resolve('frontend/assets/linger-artifacts.js') });
      await page.hover('a');
      await page.waitForFunction(value => document.querySelector('.linger-artifact-path')?.textContent === value, {}, value);
      const measure = () => page.evaluate(() => {
        const rect = e => { const r = e.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; };
        const popup = document.querySelector('.linger-artifact-path-popup'), button = popup.querySelector('button');
        return { popup: rect(popup), body: rect(document.querySelector('.linger-ui-bubble-body')), button: rect(button), path: rect(popup.querySelector('.linger-artifact-path')), hasIcon: getComputedStyle(button, '::before').maskImage !== 'none', buttonText: button.textContent, label: button.getAttribute('aria-label'), overflow: popup.scrollWidth > popup.clientWidth + 1 };
      });
      const state = await measure();
      assert.ok(state.popup.left >= state.body.left - 1 && state.popup.right <= state.body.right + 1, JSON.stringify(state));
      assert.ok(state.popup.width <= 400 && state.popup.top >= 8 && state.popup.bottom <= fixture.height - 8, JSON.stringify(state));
      assert.ok(state.popup.height <= 90 && state.path.height <= 72, 'Compact, bounded path height');
      assert.equal(state.overflow, false); assert.equal(state.hasIcon, true); assert.equal(state.buttonText, ''); assert.equal(state.label, '复制路径');
      assert.ok(state.button.width >= 40 && state.button.height >= 40);
      await page.click(popupSelector + ' button');
      assert.equal(await page.evaluate(() => window.copied), value, 'Copies the complete original path');
      await page.waitForFunction(() => document.querySelector('.linger-artifact-path-copy')?.dataset.lingerFeedback === 'success');
      assert.equal(await page.$eval(popupSelector + ' button', e => e.getAttribute('aria-label')), '复制路径');
      await page.screenshot({ path: path.join(output, fixture.name + '.png') });
      if (fixture.name === 'desktop') await page.screenshot({ path: path.join(output, 'desktop-detail.png'), captureBeyondViewport: false, clip: { x: fixture.left - 8, y: fixture.top - 8, width: fixture.bubbleWidth + 16, height: state.popup.bottom - fixture.top + 16 } });
      if (fixture.long) {
        await page.$eval('.linger-artifact-path', el => { el.scrollTop = el.scrollHeight; });
        await pause(220); assert.ok(await page.$(popupSelector), 'Scrolling within the path keeps it open');
        await page.evaluate(() => { window.failCopy = true; });
        await page.click(popupSelector + ' button');
        await page.waitForSelector('.linger-artifact-path-status[data-error]');
        const failed = await measure();
        assert.ok(failed.popup.right <= failed.body.right + 1 && !failed.overflow, 'Failure text stays inside bubble');
        await page.evaluate(() => { window.failCopy = false; });
        await page.click(popupSelector + ' button');
        await page.waitForFunction(() => !document.querySelector('.linger-artifact-path-status[data-error]'));
      }
      await page.mouse.move(fixture.width - 2, 5); await pause(260);
      assert.equal(await page.$(popupSelector), null, 'Mouse exit dismisses');
      await page.focus('a'); await page.waitForSelector(popupSelector);
      await page.waitForFunction(() => !document.querySelector('.linger-artifact-path-copy').disabled);
      await page.keyboard.press('Tab'); await pause(240);
      // Chromium also places overflowing scroll regions in the tab sequence.
      if (await page.evaluate(() => document.activeElement.matches('.linger-artifact-path'))) await page.keyboard.press('Tab');
      assert.equal(await page.$eval(popupSelector + ' button', el => el === document.activeElement), true, 'Keyboard reaches copy: ' + fixture.name + ' ' + await page.evaluate(() => document.activeElement.outerHTML.slice(0, 300)));
      await page.keyboard.press('Escape'); assert.equal(await page.$(popupSelector), null);
      await page.focus('body'); await page.hover('a'); await page.waitForSelector(popupSelector);
      await page.evaluate(() => window.dispatchEvent(new Event('resize'))); assert.equal(await page.$(popupSelector), null);
      results.push({ name: fixture.name, ...state });
      await page.close();
    }
    console.log(JSON.stringify({ ok: true, results, screenshots: output }));
  } finally { await browser.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
