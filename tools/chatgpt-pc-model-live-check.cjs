// Inspect the running Linger WebView2 picker. Never modifies model preferences
// or submits prompts; restores the previously active Linger conversation.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  // Keep the real Tauri/WebView2 window viewport and monitor DPI.
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
  let page, previous;
  try {
    page = (await browser.pages()).find(page => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(page.url()));
    assert.ok(page, 'Linger desktop main page');
    const state = await page.evaluate(() => window.__TAURI_INTERNALS__.invoke('get_state'));
    previous = state.activeSessionId;
    const target = state.sessions.find(session => session.id === process.argv[3]) ||
      state.sessions.find(session => session.platform === 'chatgpt' && session.preferredModel);
    assert.ok(target, 'ChatGPT conversation with a model preference');
    const catalog = await page.evaluate(id => window.__TAURI_INTERNALS__.invoke('linger_get_session_model', { sessionId: id }), target.id);
    assert.equal(catalog.engine, 'chatgpt');
    await page.evaluate(id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), target.id);
    await page.waitForSelector('.linger-ui-composer__model', { timeout: 30000 });
    await page.waitForFunction(label => document.querySelector('.linger-ui-composer__model')?.textContent.includes(label),
      { timeout: 30000 }, catalog.modelLabel || catalog.model);
    assert.equal(await page.$$eval('.linger-ui-composer__mode', buttons => buttons.length), 0,
      'ChatGPT does not expose an unsupported session mode');
    await page.$eval('.linger-ui-composer__model', button => button.click());
    await page.waitForFunction(count => document.querySelectorAll('[data-session-model]').length === count,
      { timeout: 30000 }, catalog.models.length);
    const selected = catalog.models.find(row => row.id === catalog.model);
    await page.waitForFunction(({ efforts, speeds }) => document.querySelectorAll('[data-session-effort]').length === efforts &&
      document.querySelectorAll('[data-session-param="serviceTier"]').length === speeds, { timeout: 30000 }, {
      efforts: selected?.efforts?.length || 0,
      speeds: selected?.params?.find(def => def.id === 'serviceTier')?.values?.length || 0,
    });
    const effortIds = await page.$$eval('[data-session-effort]', buttons => buttons.map(button => button.dataset.sessionEffort));
    assert.deepEqual(effortIds, selected?.efforts?.map(item => item.id) || []);
    const speedIds = await page.$$eval('[data-session-param="serviceTier"]', buttons => buttons.map(button => button.dataset.paramValue));
    assert.deepEqual(speedIds, selected?.params?.find(def => def.id === 'serviceTier')?.values?.map(item => item.value) || []);
    assert.equal(await page.$eval('.linger-ui-composer__model-pop', menu => {
      const rect = menu.getBoundingClientRect();
      return rect.left >= 0 && rect.right <= innerWidth && rect.top >= 0 && rect.bottom <= innerHeight;
    }), true, 'Picker fits the desktop window');
    if (process.argv[2]) {
      await page.$eval('.linger-ui-composer__model-pop', menu => { menu.scrollTop = menu.scrollHeight; });
      await page.screenshot({ path: path.resolve(process.argv[2]) });
    }
    console.log(JSON.stringify({ ok: true, models: catalog.models.length, efforts: effortIds.length,
      speeds: speedIds.length, sessionModeVisible: false, promptsSent: 0, modelPreferencesChanged: false }));
  } finally {
    if (page) {
      await page.$eval('.linger-ui-composer__model', button => {
        if (document.querySelector('.linger-ui-composer__model-pop')) button.click();
      }).catch(() => {});
      if (previous !== undefined) await page.evaluate(id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), previous);
    }
    browser.disconnect();
  }
})().catch(error => { console.error(error && error.stack || String(error)); process.exitCode = 1; });
