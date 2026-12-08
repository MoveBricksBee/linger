// Verify real model menus with the desktop debug port closed. Read-only:
// restores the active Linger chat; never restarts ChatGPT or saves preferences.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const { mainPage } = require('./desktop-cdp.cjs');
const output = path.resolve(process.argv[2] || path.join(__dirname, '../.linger-recon/model-native-live'));
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const api = async endpoint => {
  const response = await fetch(origin + endpoint + (endpoint.includes('?') ? '&' : '?') + 'k=' + encodeURIComponent(settings.mobileSyncToken),
    { signal: AbortSignal.timeout(25000) });
  const value = await response.json();
  assert.ok(response.ok && value.ok !== false, value.error || endpoint);
  return value;
};
const evaluate = (page, fn, arg) => page.evaluate('(' + fn.toString() + ')(' + JSON.stringify(arg) + ')');
async function waitFor(page, fn, arg) {
  const deadline = Date.now() + 30000;
  while (Date.now() < deadline) {
    if (await evaluate(page, fn, arg)) return;
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  throw Error('Model menu did not become ready');
}
(async () => {
  let desktop, phone, previous;
  const errors = [], writes = [];
  fs.mkdirSync(path.dirname(output), { recursive: true });
  const before = await api('/api/state');
  const activeProbe = await mainPage();
  let active;
  try { active = await evaluate(activeProbe, () => window.__TAURI_INTERNALS__.invoke('get_state').then(state => state.activeSessionId)); }
  finally { activeProbe.close(); }
  const sid = before.sessions.find(row => row.id === active && row.platform === 'chatgpt')?.id ||
    before.sessions.find(row => row.platform === 'chatgpt')?.id;
  assert.ok(sid, 'An existing ChatGPT conversation is available');
  const started = performance.now();
  const catalog = await api('/api/chatgpt/models');
  const readMs = Math.round(performance.now() - started);
  assert.equal(catalog.source, 'native', 'Exercise native fallback with CDP unavailable');
  assert.ok(catalog.models.length > 0);
  assert.equal(catalog.applied, false);
  assert.ok(!catalog.catalogError);
  assert.equal(catalog.model, '', 'Capabilities cannot invent a desktop selection');
  const hotReadMs = [];
  for (let i = 0; i < 2; i++) {
    const start = performance.now();
    const hot = await api('/api/chatgpt/models');
    hotReadMs.push(Math.round(performance.now() - start));
    assert.equal(hot.source, 'native');
    assert.equal(hot.models.length, catalog.models.length);
  }
  try {
    desktop = await mainPage();
    previous = await evaluate(desktop, () => window.__TAURI_INTERNALS__.invoke('get_state').then(state => state.activeSessionId));
    const snapshot = await evaluate(desktop, id => window.__TAURI_INTERNALS__.invoke('linger_get_session_model', { sessionId: id }), sid);
    assert.ok(snapshot.models.length > 0);
    assert.ok(!snapshot.catalogError);
    assert.equal(snapshot.applied, false);
    await evaluate(desktop, id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), sid);
    await waitFor(desktop, () => !!document.querySelector('.linger-ui-composer__model'));
    await evaluate(desktop, () => {
      if (!document.querySelector('.linger-ui-composer__model-pop')) document.querySelector('.linger-ui-composer__model').click();
    });
    await waitFor(desktop, count => document.querySelectorAll('[data-session-model]').length === count &&
      !document.querySelector('.linger-ui-composer__model-error') &&
      document.querySelector('.linger-ui-composer__model-pop')?.getAttribute('aria-busy') === 'false', catalog.models.length);
    const screenshot = await desktop.call('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(output + '-pc.png', Buffer.from(screenshot.data, 'base64'));
    phone = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    const page = await phone.newPage();
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && ['/api/reply', '/api/chatgpt/create', '/api/session-model'].includes(new URL(request.url()).pathname)) writes.push(true);
    });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + encodeURIComponent(settings.mobileSyncToken), { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(id => !!document.querySelector('.session-item[data-session-id="' + id + '"]'), {}, sid);
    await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).click(), sid);
    await page.waitForSelector('#model-peek');
    await page.$eval('#model-peek', button => button.click());
    await page.waitForFunction(count => document.querySelectorAll('#session-model-body [data-model]').length === count, {}, catalog.models.length);
    assert.equal(await page.$eval('#session-model-body', body => /9334|调试连接不可用|模型列表暂不可用/.test(body.textContent)), false);
    await page.screenshot({ path: output + '-phone.png' });
    assert.deepEqual(errors, []);
    assert.deepEqual(writes, []);
    const after = await api('/api/state');
    const preferences = state => state.sessions.map(row => [row.id, row.preferredModel || '', row.preferredEffort || '', row.preferredServiceTier || ''])
      .sort((a, b) => a[0].localeCompare(b[0]));
    assert.deepEqual(preferences(after), preferences(before), 'Inspection does not change session preferences');
    const report = { ok: true, source: catalog.source, models: catalog.models.length, readMs, hotReadMs, desktopMenu: true, phoneMenu: true,
      applied: snapshot.applied, snapshotSource: snapshot.source, pageErrors: 0, promptsSent: 0, preferencesChanged: false };
    fs.writeFileSync(output + '.json', JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (phone) await phone.close();
    if (desktop) {
      await evaluate(desktop, () => {
        if (document.querySelector('.linger-ui-composer__model-pop')) document.querySelector('.linger-ui-composer__model')?.click();
      }).catch(() => {});
      if (previous !== undefined) await evaluate(desktop, id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), previous).catch(() => {});
      desktop.close();
    }
  }
})().catch(error => { console.error(error.stack || String(error)); process.exitCode = 1; });
