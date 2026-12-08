// Verify removal of invite settings in the real desktop without resizing or sending messages.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { mainPage } = require('./desktop-cdp.cjs');
const output = path.resolve(__dirname, '../.tmp/invite-settings-native');
const hash = value => crypto.createHash('sha256').update(value).digest('hex');
(async () => {
  let page, startupError;
  const startupDeadline = Date.now() + 60000;
  while (!page && Date.now() < startupDeadline) {
    try { page = await mainPage(process.argv[2] || '9336'); }
    catch (error) { startupError = error; await new Promise(resolve => setTimeout(resolve, 1000)); }
  }
  if (!page) throw startupError;
  try {
    const readyDeadline = Date.now() + 20000;
    while (!await page.evaluate("document.readyState === 'complete' && location.origin === 'http://tauri.localhost' && !!document.querySelector('.linger-ui-app-shell')")) {
      if (Date.now() > readyDeadline) throw Error('Main desktop did not finish loading');
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    const assets = [];
    for (const name of ['SettingsModal-BoaCs-wE.js','AppShell-BD2qs8dX.js']) {
      const local = fs.readFileSync(path.resolve(__dirname, '../frontend/assets', name), 'utf8');
      const installed = await page.evaluate('fetch('+JSON.stringify('/assets/'+name)+').then(r => r.text())');
      assert.equal(hash(installed), hash(local), 'Desktop contains tested settings cleanup: ' + name);
      assets.push({name,sha256:hash(installed)});
    }
    const before = await page.evaluate(`(async () => {
      const status = await __TAURI_INTERNALS__.invoke('get_activation_status');
      return { activated: status.activated, width: innerWidth, height: innerHeight, dpr: devicePixelRatio };
    })()`);
    assert.equal(before.activated, true, 'Main desktop is activated');
    await page.evaluate(`(() => {
      if (!document.querySelector('.settings-drawer')) {
        const button = document.querySelector('[aria-label="设置"]');
        if (!button) throw Error('Settings entry is unavailable');
        button.click();
      }
    })()`);
    const deadline = Date.now() + 10000;
    while (!(await page.evaluate("!!document.querySelector('.settings-drawer .base-tabs__item')"))) {
      if (Date.now() > deadline) throw Error('Settings drawer did not open');
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    await new Promise(resolve => setTimeout(resolve, 1500));
    const after = await page.evaluate(`(async () => {
      const status = await __TAURI_INTERNALS__.invoke('get_activation_status');
      const tabs = [...document.querySelectorAll('.settings-drawer .base-tabs__item')].map(el=>el.textContent.trim());
      return { activated: status.activated, width: innerWidth, height: innerHeight, dpr: devicePixelRatio,
        tab: document.querySelector('.settings-drawer .base-tabs__item.active')?.textContent.trim(),
        drawer: !!document.querySelector('.settings-drawer'), tabs, inviteControls: !!document.querySelector('[class*="linger-ui-invite-"]'), adBanner: !!document.querySelector('.linger-ui-marquee-wrap'), accountShell: !!document.querySelector('.linger-account-host') };
    })()`);
    assert.equal(after.activated, true, 'Removing invite settings preserves the desktop license');
    assert(!after.tabs.includes('邀请解锁'));
    assert.equal(after.inviteControls, false);
    assert.equal(after.adBanner, false);
    assert.equal(after.accountShell, false);
    assert(!after.tabs.includes('Cursor 账号'));
    assert(!after.tabs.includes('其它'));
    assert.equal(after.drawer, true);
    for (const key of ['width', 'height', 'dpr']) assert.equal(after[key], before[key], 'Native viewport preserved: ' + key);
    fs.mkdirSync(output, { recursive: true });
    fs.writeFileSync(path.join(output, 'report.json'), JSON.stringify({ ok: true, assets, before, after }, null, 2));
    const shot = await page.call('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(path.join(output, 'invite-settings.png'), Buffer.from(shot.data, 'base64'));
    console.log(JSON.stringify({ ok: true, before, after }));
  } finally { page.close(); }
})().catch(error => { console.error(error); process.exitCode = 1; });
