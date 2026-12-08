// Read-only native WebView verification. Does not switch chats or write preferences.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
(async () => {
  const browser = await puppeteer.connect({browserURL:'http://127.0.0.1:' + (process.argv[2] || '9336'), defaultViewport:null});
  try {
    let page;
    for (let attempt = 0; attempt < 100 && !page; attempt++) {
      page = (await browser.pages()).find(p => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(p.url()));
      if (!page) await new Promise(resolve => setTimeout(resolve, 200));
    }
    assert(page, 'Linger main WebView available');
    await page.waitForSelector('.linger-ui-main__session-branch', {timeout:30000});
    const result = await page.evaluate(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const id = document.querySelector('.linger-ui-sidebar__item.active')?.dataset.sessionId;
      const state = await invoke('get_state');
      const session = state.sessions.find(s => s.id === id);
      if (!session) throw Error('Selected conversation not found in state');
      const map = await invoke('linger_workspace_branches', {paths:[session.workspace]});
      const key = session.workspace.trim().replace(/\\/g, '/').replace(/^\/\/\?\//, '').replace(/\/+$/, '').toLowerCase();
      const badge = document.querySelector('.linger-ui-main__session-branch');
      const bounds = badge.getBoundingClientRect();
      const toolbar = document.querySelector('.linger-ui-main__toolbar').getBoundingClientRect();
      const native = await invoke('plugin:window|inner_size', {label:'linger-authorized-main'});
      const source = await (await fetch('/assets/AppShell-BD2qs8dX.js')).text();
      return {sessionId:id, workspace:session.workspace, expectedBranch:map[key],
        displayedBranch:badge.textContent, title:badge.title, ariaLabel:badge.getAttribute('aria-label'),
        visible:bounds.width > 0 && bounds.height > 0, fitsToolbar:bounds.right <= toolbar.left,
        currentBundle:source.includes('var LingerSessionBranch ='),
        viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio}, native,
        viewportFitsWindow:Math.abs(innerWidth * devicePixelRatio - native.width) <= 3 &&
          Math.abs(innerHeight * devicePixelRatio - native.height) <= 3};
    });
    assert.equal(result.currentBundle, true);
    assert.equal(result.displayedBranch, result.expectedBranch);
    assert(result.expectedBranch, 'Selected conversation has a Git branch');
    assert.equal(result.ariaLabel, '当前分支：' + result.expectedBranch);
    assert(result.visible && result.fitsToolbar && result.viewportFitsWindow, JSON.stringify(result));
    const shot = path.join(process.env.TEMP, 'linger-session-branch-live.png');
    await page.screenshot({path:shot});
    console.log(JSON.stringify({ok:true, ...result, screenshot:shot, promptsSent:0, preferencesChanged:false}));
  } finally { browser.disconnect(); }
})().catch(e => { console.error(e.stack); process.exitCode = 1; });
