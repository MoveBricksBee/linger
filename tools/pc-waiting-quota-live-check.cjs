// Read-only checks of the running PC build; never submits prompts or changes filters.
'use strict';
const assert = require('node:assert/strict');
const { mainPage } = require('./desktop-cdp.cjs');
(async () => {
  const page = await mainPage(process.argv[2] || '9336');
  try {
    let report;
    const deadline = Date.now() + 45000;
    do {
      report = await page.evaluate(`(async () => {
        const invoke = window.__TAURI_INTERNALS__.invoke;
        const quota = (await invoke('linger_account_quota', {})).chatgpt || {};
        const percents = [quota.primary, quota.secondary].filter(Boolean)
          .map(row => row.usedPercent).filter(value => typeof value === 'number' && Number.isFinite(value));
        const expected = percents.length ? Math.max(...percents) : null;
        const engine = localStorage.getItem('linger:client-engine');
        const popup = document.querySelector('.linger-quota__pop');
        const native = await invoke('plugin:window|inner_size', {label:'linger-authorized-main'});
        return {
          tabs: [...document.querySelectorAll('.linger-ui-sidebar__status-chip-label')].map(el => el.textContent),
          engine, quotaPercent: expected, quotaError: quota.error || null,
          quotaCorrectOnPage: engine !== 'chatgpt' ? null : expected != null &&
            !!popup && popup.textContent.includes(expected + '%'),
          viewportFitsWindow: Math.abs(innerWidth * devicePixelRatio - native.width) <= 3 &&
            Math.abs(innerHeight * devicePixelRatio - native.height) <= 3
        };
      })()`);
      if (report.quotaPercent != null && report.tabs.length &&
          (report.engine !== 'chatgpt' || report.quotaCorrectOnPage)) break;
      await new Promise(resolve => setTimeout(resolve, 500));
    } while (Date.now() < deadline);
    assert.deepEqual(report.tabs, ['全部', '未读', '等待回复', '回复中', '离线']);
    assert.notEqual(report.quotaPercent, null, 'Native account usage is available');
    assert.equal(report.quotaError, null);
    if (report.engine === 'chatgpt') assert.equal(report.quotaCorrectOnPage, true);
    assert.equal(report.viewportFitsWindow, true);
    console.log(JSON.stringify({ok:true, ...report, promptsSent:0, preferencesChanged:false}));
  } finally { page.close(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
