// Use the shipped transfer controller and stylesheet, with isolated desktop/mobile backend hooks.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const browserRuntime = require('./decision-test-runtime.cjs');
const fixture = fs.readFileSync(path.join(__dirname, 'session-handoff-smoke.cjs'), 'utf8');
const { samplePreview } = vm.runInNewContext(fixture.slice(fixture.indexOf('function samplePreview'), fixture.indexOf('(async () =>')) + '\n;({ samplePreview })');
const assets = path.resolve(__dirname, '../frontend/assets');

async function pageFor(browser, desktop, size) {
  const page = await browser.newPage();
  await page.setViewport(size);
  await page.setContent('<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1"><button id="open-a">转移 A</button><button id="open-b">转移 B</button><main class="linger-ui-main__body"></main>');
  await page.addStyleTag({ path: path.join(assets, 'linger-session-handoff.css') });
  await page.evaluate(({ desktop, sample }) => {
    const events = { preview: [], folder: [], start: [] };
    let heldPreview = null;
    let holdPreview = false;
    let resolveFolder = null;
    let exportDir = sample.exportDir;
    function request(req) {
      if (req.op === 'status') return { handoffs: [] };
      if (req.op === 'preview') {
        events.preview.push(req.sourceId);
        const available = sample.groups[0].sessions[0];
        const result = { ...sample, sourceId: req.sourceId, sourceTitle: 'fixture ' + req.sourceId,
          selectedTargetId: req.targetId || available.id, exportDir };
        if (holdPreview && req.sourceId === 'fixture-a') {
          holdPreview = false;
          return new Promise(resolve => { heldPreview = () => resolve(result); });
        }
        return result;
      }
      if (req.op === 'start') {
        events.start.push(req);
        return { handoff: { id: 'fixture-handoff', sourceId: req.sourceId, targetId: req.targetId,
          targetTitle: 'target', targetEngine: 'chatgpt', phase: 'completed', sourceClosed: true } };
      }
      return {};
    }
    if (desktop) window.__TAURI_INTERNALS__ = { invoke(cmd, args) {
      if (cmd === 'pick_folder') {
        events.folder.push(args);
        return new Promise(resolve => { resolveFolder = resolve; });
      }
      return Promise.resolve(request(args.request));
    }};
    window.fixture = { events, request,
      holdPreview: () => { holdPreview = true; },
      resolvePreview: () => heldPreview?.(),
      resolveFolder: () => resolveFolder?.('/fixture/archive'),
      withoutDir: () => { exportDir = ''; } };
  }, { desktop, sample: samplePreview() });
  await page.addScriptTag({ path: path.join(assets, 'linger-session-handoff.js') });
  await page.evaluate(desktop => {
    if (desktop) window.lingerSessionHandoff.bindDesktop({ toast() {}, openTarget() {} });
    else window.lingerSessionHandoff.bindPhone({ request: window.fixture.request, toast() {}, openTarget() {} });
    document.getElementById('open-a').onclick = () => window.lingerSessionHandoff.open('fixture-a');
    document.getElementById('open-b').onclick = () => window.lingerSessionHandoff.open('fixture-b');
  }, desktop);
  return page;
}

(async () => {
  const browser = await browserRuntime.puppeteer().launch({ executablePath: browserRuntime.browserPath(), headless: true });
  try {
    const page = await pageFor(browser, true, { width: 1000, height: 700 });
    const overlay = '#linger-session-handoff-overlay:not([hidden])';
    await page.click('#open-a');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-a'));
    assert.equal(await page.evaluate(() => document.activeElement.getAttribute('role')), 'dialog');
    await page.keyboard.down('Shift');
    await page.keyboard.press('Tab');
    await page.keyboard.up('Shift');
    assert.equal(await page.evaluate(() => document.activeElement.textContent), '开始转移');
    await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => document.activeElement.getAttribute('aria-label')), '关闭');

    const alternative = '[data-target-id="grok-1"]';
    await page.focus(alternative);
    await page.keyboard.press('Enter');
    await page.waitForFunction(sel => document.querySelector(sel)?.getAttribute('aria-checked') === 'true', {}, alternative);
    assert.equal(await page.evaluate(() => document.activeElement.dataset.targetId), 'grok-1');
    assert.equal(await page.$eval(alternative, el => el.tabIndex), 0);
    await page.keyboard.press('Escape');
    assert.equal(await page.$(overlay), null);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'open-a');

    await page.evaluate(() => window.fixture.holdPreview());
    await page.click('#open-a');
    await page.keyboard.press('Escape');
    await page.click('#open-b');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-b'));
    await page.evaluate(() => window.fixture.resolvePreview());
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.match(await page.$eval('.lsh-header__sub', el => el.textContent), /fixture-b/);
    await page.keyboard.press('Escape');

    await page.evaluate(() => window.fixture.withoutDir());
    await page.click('#open-a');
    await page.waitForSelector('.lsh-footer .lsh-btn--primary:not([disabled])');
    await page.evaluate(() => {
      const button = document.querySelector('.lsh-footer .lsh-btn--primary');
      button.click(); button.click();
    });
    assert.equal(await page.evaluate(() => window.fixture.events.folder.length), 1);
    await page.keyboard.press('Escape');
    await page.click('#open-b');
    await page.waitForFunction(() => document.querySelector('.lsh-header__sub')?.textContent.includes('fixture-b'));
    await page.evaluate(() => window.fixture.resolveFolder());
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.equal(await page.evaluate(() => window.fixture.events.start.length), 0);
    assert.match(await page.$eval('.lsh-header__sub', el => el.textContent), /fixture-b/);
    await page.close();

    for (const size of [{ width: 320, height: 568 }, { width: 390, height: 844 }]) {
      const phone = await pageFor(browser, false, { ...size, isMobile: true, hasTouch: true });
      await phone.click('#open-a');
      await phone.waitForSelector('.lsh-footer .lsh-btn--primary:not([disabled])');
      const layout = await phone.evaluate(() => {
        const box = document.querySelector('.lsh-dialog');
        const body = document.querySelector('.lsh-body');
        const footer = document.querySelector('.lsh-footer');
        return { width: box.getBoundingClientRect().width, contentWidth: body.clientWidth,
          scrollWidth: body.scrollWidth, contentHeight: body.clientHeight,
          scrollHeight: body.scrollHeight, actionBottom: footer.getBoundingClientRect().bottom };
      });
      assert.ok(layout.width <= size.width, JSON.stringify(layout));
      assert.ok(layout.scrollWidth <= layout.contentWidth + 1, JSON.stringify(layout));
      if (size.width === 320) assert.ok(layout.scrollHeight > layout.contentHeight, JSON.stringify(layout));
      assert.ok(layout.actionBottom <= size.height + 1, JSON.stringify(layout));
      await phone.close();
    }
    console.log('Handoff modal: keyboard selection/focus, stale preview, one folder picker, and mobile layouts at 320×568 / 390×844 passed.');
  } finally {
    await browser.close();
  }
})().catch(err => { console.error(err); process.exitCode = 1; });
