// Read-only verification of the deployed desktop. Preserves the native viewport.
// node tools/desktop-polish-live-check.cjs [port] [frontend snapshot] [output JSON]
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const frontend = path.resolve(process.argv[3] || path.join(__dirname, '../frontend'));
const hash = data => crypto.createHash('sha256').update(data).digest('hex');
(async () => {
  const origin = 'http://127.0.0.1:' + (process.argv[2] || '9336');
  let browser;
  const deadline = Date.now() + 30000;
  while (!browser && Date.now() < deadline) {
    try { browser = await puppeteer.connect({ browserURL: origin, defaultViewport: null, protocolTimeout: 5000 }); }
    catch (error) {
      if (Date.now() + 300 >= deadline) throw error;
      await new Promise(resolve => setTimeout(resolve, 300));
    }
  }
  assert.ok(browser, 'Native WebView debugger is ready');
  try {
    let page;
    while (!page && Date.now() < deadline) {
      page = (await browser.pages()).find(page => /^http:\/\/tauri\.localhost\/(?:index\.html)?(?:[?#]|$)/.test(page.url()));
      if (!page) await new Promise(resolve => setTimeout(resolve, 250));
    }
    assert.ok(page, 'Main desktop WebView is ready');
    await page.waitForSelector('.linger-ui-sidebar', { timeout: 30000 });
    const assets = ['index.html', 'assets/AppShell-BD2qs8dX.js', 'assets/linger-sidebar.css', 'assets/linger-desktop-polish.css'];
    const served = await page.evaluate(async assets => Object.fromEntries(await Promise.all(assets.map(async asset => {
      const response = await fetch('/' + asset, { cache: 'no-store' });
      if (!response.ok) throw Error(asset + ': ' + response.status);
      return [asset, await response.text()];
    }))), assets);
    const assetChecks = Object.fromEntries(assets.map(asset => [asset, hash(served[asset]) === hash(fs.readFileSync(path.join(frontend, asset)))]));
    assert.ok(Object.values(assetChecks).every(Boolean), 'Running assets match the frozen release snapshot');
    const ui = await page.evaluate(async () => {
      const rect = el => el.getBoundingClientRect().toJSON();
      const sidebar = document.querySelector('.linger-ui-sidebar');
      const filter = sidebar.querySelector('.linger-ui-sidebar__status-filter');
      const native = await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size', { label: 'linger-authorized-main' });
      const rows = [...document.querySelectorAll('.linger-ui-msgs > .linger-ui-msg-row')];
      const input = document.querySelector('.linger-ui-composer__input-wrap');
      const controls = [...document.querySelectorAll('.linger-ui-titlebar .base-select__trigger, .linger-ui-titlebar .linger-titlebar-settings, .linger-ui-titlebar .linger-ui-status-btn')]
        .filter(el => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0).map(rect);
      return {
        version: document.querySelector('.linger-ui-titlebar__version')?.textContent.trim() || '',
        nativeViewport: Math.abs(innerWidth * devicePixelRatio - native.width) <= 3 && Math.abs(innerHeight * devicePixelRatio - native.height) <= 3,
        viewport: { width: innerWidth, height: innerHeight, dpr: devicePixelRatio }, native,
        messages: { clientWidth: document.querySelector('.linger-ui-msgs').clientWidth,
          paddingLeft: parseFloat(getComputedStyle(document.querySelector('.linger-ui-msgs')).paddingLeft),
          paddingRight: parseFloat(getComputedStyle(document.querySelector('.linger-ui-msgs')).paddingRight) },
        styleLoaded: !![...document.styleSheets].find(sheet => sheet.href?.includes('linger-desktop-polish.css') && !sheet.disabled),
        collapsed: sidebar.classList.contains('collapsed'), sidebarFits: sidebar.scrollWidth <= sidebar.clientWidth + 1,
        groupHeights: [...sidebar.querySelectorAll('.linger-ui-sidebar__group-head')].map(el => el.getBoundingClientRect().height),
        miniHeights: [...sidebar.querySelectorAll('.linger-ui-mini-avatar')].map(el => el.getBoundingClientRect().height),
        filterIndicator: filter ? { content: getComputedStyle(filter, '::before').content, transition: getComputedStyle(filter, '::before').transitionDuration } : null,
        controls, rows: rows.map(rect), input: input && rect(input),
        messagesFit: document.querySelector('.linger-ui-msgs').scrollWidth <= document.querySelector('.linger-ui-msgs').clientWidth + 1,
      };
    });
    assert.ok(ui.nativeViewport && ui.styleLoaded && ui.sidebarFits && ui.messagesFit, 'Native viewport and visible layout are preserved');
    assert.ok(ui.controls.every(box => Math.abs(box.height - 28) < 1 && box.left >= 0 && box.right <= ui.viewport.width + 1), 'Unified toolbar is visible and fits');
    assert.ok(ui.rows.every(box => Math.abs(box.width - (ui.messages.clientWidth - ui.messages.paddingLeft - ui.messages.paddingRight)) <= 1),
      'Messages fill the available conversation width');
    if (ui.collapsed) assert.ok(ui.miniHeights.every(height => Math.abs(height - 32) < 1), 'Collapsed shortcuts retain their height');
    else {
      assert.ok(ui.groupHeights.every(height => Math.abs(height - 30) < 1), 'Group spacing uses the compact desktop style');
      assert.ok(ui.filterIndicator && ui.filterIndicator.content !== 'none', 'Sliding selection surface exists');
    }
    const result = { ok: true, assetChecks, ui, preferencesChanged: false, promptsSent: 0 };
    if (process.argv[4]) fs.writeFileSync(path.resolve(process.argv[4]), JSON.stringify(result, null, 2));
    console.log(JSON.stringify(result));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
