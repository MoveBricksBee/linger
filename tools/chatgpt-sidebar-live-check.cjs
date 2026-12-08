// Read-only verification of the currently running Linger desktop UI.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
(async () => {
  // Connecting to a native WebView must never apply Puppeteer's 800x600 viewport.
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + (process.argv[2] || '9336'), defaultViewport: null });
  try {
    const page = (await browser.pages()).find(page => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(page.url()));
    assert.ok(page, 'Main Linger WebView');
    await page.waitForSelector('.linger-ui-sidebar__list', { timeout: 30000 });
    const result = await page.evaluate(async () => {
      const source = await (await fetch('/assets/AppShell-BD2qs8dX.js')).text();
      const client = localStorage.getItem('linger:client-engine');
      const groups = Array.from(document.querySelectorAll('.linger-ui-sidebar__group-head'), el => el.dataset.groupKey);
      const saved = JSON.parse(localStorage.getItem('linger.sidebar.groupOrder.chatgpt.v1') || '[]');
      const ranks = groups.map(key => saved.indexOf(key));
      const nativeSize = await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size', { label: 'linger-authorized-main' });
      const scale = await window.__TAURI_INTERNALS__.invoke('plugin:window|scale_factor', { label: 'linger-authorized-main' });
      return { client, groupCount: groups.length, savedCount: saved.length,
        viewport: { width: innerWidth, height: innerHeight, scale: devicePixelRatio },
        viewportFitsWindow: Math.abs(innerWidth * devicePixelRatio - nativeSize.width) <= 3 &&
          Math.abs(innerHeight * devicePixelRatio - nativeSize.height) <= 3,
        fixedBundle: source.includes('linger.sidebar.groupOrder.chatgpt.v1') && source.includes('let groupCwd = lingerIsChatgptClient() ? ""'),
        orderMatches: ranks.every((rank, i) => rank >= 0 && (i === 0 || rank > ranks[i - 1])),
        modeVisible: !!document.querySelector('.linger-ui-composer__mode'),
        modelVisible: !!document.querySelector('.linger-ui-composer__model') };
    });
    assert.equal(result.fixedBundle, true, 'Running executable embeds the fixed bundle');
    assert.equal(result.viewportFitsWindow, true, 'WebView fills the native client area without a debug viewport override');
    assert.equal(result.client, 'chatgpt', 'ChatGPT client currently selected');
    assert.equal(result.modeVisible, false, 'Unsupported session mode absent');
    assert.equal(result.orderMatches, true, 'Rendered project order matches the saved order');
    console.log(JSON.stringify({ ok: true, ...result, promptsSent: 0, preferencesChanged: false }));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
