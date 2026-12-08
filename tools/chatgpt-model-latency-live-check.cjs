// Read-only measurements of the running desktop and phone model menus.
// Does not create chats, change model settings or send prompts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);
const api = async endpoint => {
  const response = await fetch(origin + endpoint + (endpoint.includes('?') ? '&' : '?') + 'k=' + auth,
    { signal: AbortSignal.timeout(15000) });
  const value = await response.json();
  assert.ok(response.ok && value.ok !== false, value.error || endpoint);
  return value;
};
async function menuTiming(page, trigger, options, close) {
  await page.waitForSelector(trigger);
  await page.$eval(trigger, button => button.click());
  await page.waitForSelector(options, { timeout: 15000 });
  await close();
  return page.evaluate(({ trigger, options }) => new Promise((resolve, reject) => {
    const start = performance.now();
    document.querySelector(trigger).click();
    const inspect = () => {
      if (document.querySelector(options)) { observer.disconnect(); clearTimeout(timer); resolve(Math.round(performance.now() - start)); }
    };
    const observer = new MutationObserver(inspect);
    const timer = setTimeout(() => { observer.disconnect(); reject(new Error('Model menu did not open')); }, 15000);
    observer.observe(document.body, { childList: true, subtree: true });
    inspect();
  }), { trigger, options });
}
(async () => {
  const timings = [];
  let catalog;
  for (let i = 0; i < 6; i++) {
    const start = performance.now();
    catalog = await api('/api/chatgpt/models');
    timings.push({ ms: Math.round(performance.now() - start), source: catalog.source, models: catalog.models.length });
  }
  const state = await api('/api/state');
  const session = state.sessions.find(row => row.id === process.argv[2]) || state.sessions.find(row => row.platform === 'chatgpt' && row.preferredModel);
  assert.ok(session, 'A ChatGPT session is available');
  let phone, desktop, desktopPage, previous;
  const errors = [], mutations = [];
  try {
    phone = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
    const page = await phone.newPage();
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && ['/api/reply', '/api/chatgpt/create', '/api/session-model'].includes(new URL(request.url()).pathname)) mutations.push(true);
    });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(id => Array.from(document.querySelectorAll('.session-item')).some(row => row.dataset.sessionId === id), {}, session.id);
    await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).click(), session.id);
    const phoneOpenMs = await menuTiming(page, '#model-peek', '#session-model-body [data-model]',
      () => page.$eval('#session-model-close', button => button.click()));
    desktop = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
    desktopPage = (await desktop.pages()).find(page => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(page.url()));
    assert.ok(desktopPage, 'Linger desktop is available');
    previous = await desktopPage.evaluate(() => window.__TAURI_INTERNALS__.invoke('get_state').then(state => state.activeSessionId));
    await desktopPage.evaluate(id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), session.id);
    const desktopOpenMs = await menuTiming(desktopPage, '.linger-ui-composer__model', '[data-session-model]',
      () => desktopPage.$eval('.linger-ui-composer__model', button => button.click()));
    assert.deepEqual(errors, []);
    assert.deepEqual(mutations, []);
    const report = { ok: true, reads: timings, phoneOpenMs, desktopOpenMs, pageErrors: errors.length, promptsSent: 0, modelPreferencesChanged: false };
    if (process.argv[3]) fs.writeFileSync(path.resolve(process.argv[3]), JSON.stringify(report, null, 2));
    console.log(JSON.stringify(report));
  } finally {
    if (phone) await phone.close();
    if (desktopPage) {
      await desktopPage.$eval('.linger-ui-composer__model', button => { if (document.querySelector('.linger-ui-composer__model-pop')) button.click(); }).catch(() => {});
      if (previous !== undefined) await desktopPage.evaluate(id => window.__TAURI_INTERNALS__.invoke('set_active_session', { id }), previous).catch(() => {});
    }
    desktop?.disconnect();
  }
})().catch(error => { console.error(error.stack || error); process.exitCode = 1; });
