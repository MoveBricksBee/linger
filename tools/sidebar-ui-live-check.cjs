// Read-only check of embedded sidebar assets and native viewport after deployment.
// node tools/sidebar-ui-live-check.cjs [CDP port] [output JSON]
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const frontendRoot = process.argv[4] ? path.resolve(process.argv[4]) : path.join(root, 'frontend');
const hash = value => crypto.createHash('sha256').update(value).digest('hex');
(async () => {
  const browserURL = 'http://127.0.0.1:' + (process.argv[2] || '9336');
  let browser;
  const connectionDeadline = Date.now() + 30000;
  while (!browser && Date.now() < connectionDeadline) {
    try {
      const response = await fetch(browserURL + '/json/version', { signal: AbortSignal.timeout(1500) });
      const version = await response.json();
      browser = await puppeteer.connect({ browserWSEndpoint: version.webSocketDebuggerUrl, defaultViewport: null, protocolTimeout: 5000 });
    }
    catch (error) {
      if (Date.now() + 250 >= connectionDeadline) throw error;
      await new Promise(resolve => setTimeout(resolve, 250));
    }
  }
  assert.ok(browser, 'Native debugger endpoint becomes available');
  try {
    let page;
    const deadline = Date.now() + 30000;
    while (!page && Date.now() < deadline) {
      page = (await browser.pages()).find(page => /^http:\/\/tauri\.localhost\/(?:index\.html)?(?:[?#]|$)/.test(page.url()));
      if (!page) await new Promise(resolve => setTimeout(resolve, 250));
    }
    assert.ok(page, 'Main Linger WebView exists');
    await page.waitForSelector('.linger-ui-sidebar', { timeout: 30000 });
    const assets = ['assets/AppShell-BD2qs8dX.js', 'assets/linger-sidebar.css', 'index.html'];
    const served = await page.evaluate(async assets => Object.fromEntries(await Promise.all(assets.map(async asset => {
      const response = await fetch('/' + asset, { cache: 'no-store' });
      if (!response.ok) throw Error(asset + ': ' + response.status);
      return [asset, await response.text()];
    }))), assets);
    const assetChecks = Object.fromEntries(assets.map(asset => [asset,
      hash(served[asset]) === hash(fs.readFileSync(path.join(frontendRoot, asset)))]));
    assert.ok(Object.values(assetChecks).every(Boolean), 'Running executable serves the current sidebar source');
    const ui = await page.evaluate(async () => {
      const aside = document.querySelector('.linger-ui-sidebar');
      const collapsed = aside.classList.contains('collapsed');
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const native = await invoke('plugin:window|inner_size', { label: 'linger-authorized-main' });
      const rows = [...aside.querySelectorAll('.linger-ui-sidebar__item')];
      return {
        collapsed, rowCount: rows.length,
        sidebarWidth: aside.getBoundingClientRect().width,
        filterRows: new Set([...aside.querySelectorAll('.linger-ui-sidebar__status-chip:not(:disabled)')].map(el => Math.round(el.getBoundingClientRect().top))).size,
        headerCount: aside.querySelector('.linger-ui-sidebar__header-title .linger-ui-sidebar__count')?.textContent || '',
        filterSummary: aside.querySelector('.linger-ui-sidebar__filter-count')?.textContent || null,
        clearFilterAvailable: !!aside.querySelector('.linger-ui-sidebar__clear-filters'),
        locatorAvailable: !!aside.querySelector('.linger-ui-sidebar__locate'),
        preciseCounts: [...aside.querySelectorAll('.linger-ui-sidebar__status-chip-count')].every(el => {
          const actual = Number(el.getAttribute('aria-label'));
          return el.textContent === (actual > 99 ? '99+' : String(actual));
        }),
        chips: [...aside.querySelectorAll('.linger-ui-sidebar__status-chip-label')].map(el => el.textContent),
        primary: !!aside.querySelector('.linger-ui-sidebar__primary .linger-ui-sidebar__new-session'),
        duplicateSearch: !!aside.querySelector('.linger-ui-sidebar__footer-icon-btn'),
        semanticTitles: rows.every(row => !!row.querySelector('button.linger-ui-sidebar__item-info, .linger-ui-sidebar__rename-input')),
        offlineReadable: rows.filter(row => row.classList.contains('linger-ui-sidebar__item--offline')).every(row => getComputedStyle(row).opacity === '1'),
        resizeTarget: collapsed ? null : aside.querySelector('.linger-ui-sidebar__resizer')?.getBoundingClientRect().width,
        fits: aside.scrollWidth <= aside.clientWidth + 1,
        nativeViewport: Math.abs(innerWidth * devicePixelRatio - native.width) <= 3 && Math.abs(innerHeight * devicePixelRatio - native.height) <= 3,
        viewport: { width: innerWidth, height: innerHeight, dpr: devicePixelRatio }
      };
    });
    assert.equal(ui.nativeViewport, true, 'Native viewport is preserved');
    assert.ok(ui.fits && ui.semanticTitles && ui.offlineReadable);
    assert.equal(ui.duplicateSearch, false);
    if (!ui.collapsed) {
      assert.ok(ui.chips.includes('等你'));
      assert.ok(ui.resizeTarget >= 6);
      assert.ok(ui.locatorAvailable && ui.preciseCounts);
      if (ui.sidebarWidth >= 300) assert.equal(ui.filterRows, 1);
      assert.equal(ui.filterSummary, null, 'No duplicate filter count below the status tabs');
      assert.equal(ui.clearFilterAvailable, false, 'Removed clear-filter button stays absent');
    }
    const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8').replace(/^\uFEFF/, ''));
    const mobile = await fetch('http://127.0.0.1:' + settings.mobileSyncPort + '/app.css', { signal: AbortSignal.timeout(5000) });
    assert.ok(mobile.ok, 'Embedded phone service responds');
    const mobileCssMatches = hash(await mobile.text()) === hash(fs.readFileSync(path.join(root, 'src-tauri/src/mobile/web/app.css')));
    assert.equal(mobileCssMatches, true);
    const result = { ok: true, assetChecks, ui, mobileCssMatches, promptsSent: 0, preferencesChanged: false };
    if (process.argv[3]) fs.writeFileSync(path.resolve(process.argv[3]), JSON.stringify(result, null, 2));
    console.log(JSON.stringify(result));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
