// Browser fixture for the shipped phone account coordinator. All accounts and
// devices are synthetic and all network requests are confined to loopback.
'use strict';
const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const childProcess = require('node:child_process');
const { syncBuiltinESMExports } = require('node:module');
const runtime = require('./decision-test-runtime.cjs');

(async () => {
  const spawn = childProcess.spawn;
  childProcess.spawn = (command, args, options) => spawn(command, args, { ...options, windowsHide: true });
  syncBuiltinESMExports();
  const { loadPhoneShell } = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')));
  const shell = loadPhoneShell(path.resolve(__dirname, '../src-tauri/src/mobile/web'));
  const devices = [
    { id: 'online-device', name: '在线测试电脑', online: true },
    { id: 'offline-device', name: '离线测试电脑', online: false },
  ];
  let connectionResult = 'network';
  // Keep the real phone DOM and account code. Substitute only the unrelated
  // chat startup with a spy so this checks account transitions, not SSE.
  const shippedApp = shell.resources.get('/app.js').bytes.toString('utf8');
  const originalBoot = 'window.LingerMobileAccounts.boot(window.lingerStartMobile);';
  assert.ok(shippedApp.includes(originalBoot));
  const phoneApp = shippedApp.replace(originalBoot, `
    (function () {
      const accountPut = LingerAccountStore.AccountStore.prototype.put;
      const race = new URLSearchParams(location.search).has('race');
      let delayed = false;
      window.fixtureStarts = [];
      if (race) LingerAccountStore.AccountStore.prototype.put = async function (table, row) {
        const committed = await accountPut.call(this, table, row);
        if (!delayed && table === 'meta' && row.id === 'connection') {
          delayed = true;
          await new Promise(resolve => { window.releaseFirstConnectionWrite = resolve; });
        }
        return committed;
      };
      LingerMobileAccounts.boot(async context => {
        window.fixtureStarts.push(context.metadata.workspaceId);
        context.root.querySelector('#pair-screen').hidden = true;
        context.root.querySelector('#list-screen').hidden = false;
      }).then(() => { window.fixtureBootDone = true; });
    })();
  `);
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    const json = (status, body) => res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(body));
    if (url.pathname === '/_account/me') return json(200, { kind: 'phone', userId: 'fixture', email: 'fixture@example.invalid' });
    if (url.pathname === '/api/connection') {
      if (connectionResult === 'network') return json(503, {});
      if (connectionResult === 'devices') return json(409, { error: 'device_selection_required', devices });
      const workspaceId = url.searchParams.get('device') === 'online-device' ? 'workspace-two' : 'workspace-one';
      return json(200, { userId: 'fixture', workspaceId, generation: 1, capabilities: ['workspace-guard-v1'] });
    }
    if (url.pathname.startsWith('/api/')) return json(200, { ok: true });
    if (url.pathname === '/app.js') return res.writeHead(200, { 'Content-Type': 'text/javascript' }).end(phoneApp);
    const asset = shell.resources.get(url.pathname === '/phone/' ? '/index.html' : url.pathname);
    if (!asset) return res.writeHead(404).end();
    res.writeHead(200, { 'Content-Type': asset.type }).end(asset.bytes);
  });
  let browser;
  try {
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const origin = 'http://127.0.0.1:' + server.address().port;
    browser = await runtime.puppeteer().launch({ executablePath: runtime.browserPath(), headless: true });
    const versions = [];
    async function newPhone(suffix) {
      const context = await browser.createBrowserContext();
      const page = await context.newPage();
      page.on('pageerror', error => versions.push(error.message));
      page.setDefaultTimeout(9000);
      await page.setViewport({ width: 390, height: 700, isMobile: true, hasTouch: true });
      await page.setRequestInterception(true);
      page.on('request', request => {
        if (new URL(request.url()).origin === origin) request.continue().catch(() => {});
        else request.abort().catch(() => {});
      });
      await page.evaluateOnNewDocument(() => {
        const timer = window.setTimeout.bind(window);
        window.setTimeout = (handler, delay, ...args) => timer(handler, delay === 8000 ? 500 : delay, ...args);
      });
      await page.goto(origin + '/phone/' + suffix + '#s=fixture-phone-token', { waitUntil: 'domcontentloaded' });
      return { page, context };
    }
    const recovering = await newPhone('');
    try {
      const { page } = recovering;
      await page.waitForFunction(() => document.querySelector('#account-err').textContent.includes('电脑离线'));
      assert.equal(await page.$('[data-choose-device]'), null);
      await page.type('#account-login-email', 'draft@example.invalid');
      connectionResult = 'devices';
      await page.waitForSelector('[data-choose-device]', { visible: true });
      assert.equal(await page.$eval('#account-login-email', node => node.value), 'draft@example.invalid');
      await page.click('[data-choose-device]');
      await page.waitForSelector('.account-devices[open]');
      const device = idx => `.account-devices button:nth-of-type(${idx})`;
      assert.equal(await page.$eval(device(2), node => node.disabled), true);
      await page.evaluate(async () => {
        const db = await LingerAccountStore.AccountStore.open();
        await db.identity(null, () => {});
        db.db.close();
      });
      await page.click(device(1));
      await page.waitForFunction(() => document.querySelector('.account-devices p').textContent === 'account_revision_conflict');
      assert.equal(await page.$eval(device(1), node => node.disabled), false);
      assert.equal(await page.$eval(device(2), node => node.disabled), true);
      await page.keyboard.press('Escape');
      await page.waitForFunction(() => !document.querySelector('.account-devices'));
    } catch (error) {
      console.error('Recovering phone fixture:', versions, await recovering.page.evaluate(() => [
        document.querySelector('#account-err')?.textContent, typeof LingerMobileAccounts, window.fixtureBootDone,
      ]));
      throw error;
    } finally { await recovering.context.close(); }

    connectionResult = 'ready';
    const racing = await newPhone('?race=1');
    try {
      const { page } = racing;
      await page.waitForFunction(() => typeof window.releaseFirstConnectionWrite === 'function');
      await page.evaluate(async () => {
        const db = await LingerAccountStore.AccountStore.open();
        await db.identity(null, (meta, accounts) => {
          accounts.find(account => account.id === meta.activeAccountId).selectedDeviceId = 'online-device';
        });
        db.db.close();
        window.dispatchEvent(new Event('focus'));
      });
      await page.waitForFunction(() => window.fixtureStarts?.includes('workspace-two'));
      await page.evaluate(() => window.releaseFirstConnectionWrite());
      await page.waitForFunction(() => window.fixtureBootDone);
      assert.deepEqual(await page.evaluate(() => window.fixtureStarts), ['workspace-two']);
      assert.match(await page.evaluate(() => LingerMobileAccounts.activeScope()), /workspace-two/);
    } finally { await racing.context.close(); }
    assert.deepEqual(versions, []);
    console.log('PASS: pairing retry restores the latest chooser; failed device choice keeps offline choices disabled; superseded account context never starts');
  } finally {
    await browser?.close();
    if (server.listening) { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
  }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
