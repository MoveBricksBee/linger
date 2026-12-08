// Read-only check of the running release. Opens the phone picker without
// creating a conversation, changing desktop settings, or sending a prompt.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);

(async () => {
  const source = await (await fetch(origin + '/app.js', { signal: AbortSignal.timeout(30000) })).text();
  assert.ok(source.includes('compose-chatgpt-speed-block'), 'New phone assets are served');
  const catalog = await (await fetch(origin + '/api/chatgpt/models?k=' + auth,
    { signal: AbortSignal.timeout(30000) })).json();
  assert.equal(catalog.ok, true);
  assert.ok(catalog.models.some(row => row.efforts?.length && row.params?.some(def => def.id === 'serviceTier')));
  const existingSession = process.argv[3];
  if (existingSession) {
    const response = await fetch(origin + '/api/session-model?k=' + auth + '&sessionId=' + encodeURIComponent(existingSession));
    const model = await response.json();
    assert.equal(response.status, 200, model.error || 'Existing-session model route');
    assert.equal(model.engine, 'chatgpt');
    assert.equal(model.models.length, catalog.models.length);
  }
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  try {
    const page = await browser.newPage();
    const errors = [], mutations = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (['/api/chatgpt/create', '/api/reply', '/api/session-model'].some(route =>
        new URL(request.url()).pathname === route) && request.method() === 'POST') mutations.push(new URL(request.url()).pathname);
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded', timeout: 30000 });
    await page.waitForSelector('.session-item', { timeout: 30000 });
    if (existingSession) {
      await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).click(), existingSession);
      await page.waitForSelector('#chat-screen:not([hidden])');
      await page.$eval('#model-peek', el => el.click());
      await page.waitForFunction(count => document.querySelectorAll('#session-model-body [data-model]').length === count,
        { timeout: 30000 }, catalog.models.length);
      await page.$eval('#session-model-close', el => el.click());
      await page.$eval('#back-btn', el => el.click());
      await page.waitForSelector('#list-screen:not([hidden])');
    }
    await page.$eval('#compose-btn', el => el.click());
    await page.waitForFunction(() => !document.getElementById('compose-grok-model-peek').disabled, { timeout: 30000 });
    await page.$eval('#compose-grok-model-peek', el => el.click());
    await page.waitForSelector('#compose-model-sheet:not([hidden])');
    // The client's Default choice has no explicit parameters. Select a model
    // locally in the phone form only; closing the form discards the selection.
    const row = catalog.models.find(row => row.efforts?.length && row.params?.some(def => def.id === 'serviceTier'));
    await page.$$eval('#compose-model-list [data-model]', (buttons, id) => buttons.find(button => button.dataset.model === id).click(), row.id);
    await page.waitForSelector('#compose-grok-effort-block:not([hidden])');
    await page.waitForSelector('#compose-chatgpt-speed-block:not([hidden])');
    const efforts = await page.$$eval('#compose-grok-effort [data-effort]', buttons => buttons.map(button => button.dataset.effort));
    assert.deepEqual(efforts, row.efforts.map(item => item.id));
    const tiers = await page.$$eval('#compose-chatgpt-speed [data-service-tier]', buttons => buttons.map(button => button.dataset.serviceTier));
    assert.deepEqual(tiers, row.params.find(def => def.id === 'serviceTier').values.map(item => item.value));
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
    if (process.argv[2]) await page.screenshot({ path: path.resolve(process.argv[2]) });
    assert.deepEqual(errors, []);
    assert.deepEqual(mutations, []);
    console.log(JSON.stringify({ ok: true, models: catalog.models.length, effortOptions: efforts.length,
      speedOptions: tiers.length, pageErrors: errors.length, promptsSent: 0 }));
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
