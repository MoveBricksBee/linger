// Read-only installed-build check. No prompts, credentials or client restart.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const output = path.resolve(__dirname, '../.linger-recon/api-key-auth-20261104');
const before = process.argv.includes('--before');
(async () => {
  let browser;
  try { browser = await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null}); }
  catch (error) {
    if (!before) throw error;
    // A normal launch may have no CDP. Capture IDs from the existing store
    // without enabling debugging or restarting it during the baseline check.
    const store = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/sessions.json'), 'utf8'));
    assert.ok(Array.isArray(store.sessions));
    const snapshot = {sessionIds:store.sessions.map(row => row.id),source:'store',
      nativeBusy:store.sessions.filter(row => row.chatgptTransport === 'silent' && ['running','sending'].includes(row.chatgptNativeState)).length};
    fs.mkdirSync(output, {recursive:true});
    fs.writeFileSync(path.join(output, 'live-before.json'), JSON.stringify(snapshot, null, 2));
    console.log(JSON.stringify({ok:true,stage:'before',source:'store',sessionCount:snapshot.sessionIds.length,nativeBusy:snapshot.nativeBusy,modelCalls:0}));
    return;
  }
  try {
    // A test host can have the same native URL. Match the production bridge.
    const bridgePort = Number(fs.readFileSync(path.join(process.env.USERPROFILE, '.cursor/linger-bridge.port'), 'utf8').trim());
    const matches = [];
    for (const candidate of await browser.pages()) {
      if (!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(candidate.url())) continue;
      const matchesBridge = await candidate.evaluate(async expected => {
        const state = await window.__TAURI_INTERNALS__.invoke('get_state', {});
        return state.bridgePort === expected;
      }, bridgePort).catch(() => false);
      if (matchesBridge) matches.push(candidate);
    }
    assert.equal(matches.length, 1, 'exactly one production backend must match the bridge');
    const page = matches[0];
    const snapshot = await page.evaluate(async refresh => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      if (refresh) await invoke('linger_chatgpt_quota_refresh', {});
      const state = await invoke('get_state', {});
      const quota = (await invoke('linger_account_quota', {})).chatgpt || {};
      const native = await invoke('plugin:window|inner_size', {label:'linger-authorized-main'});
      return {sessionIds:state.sessions.map(row => row.id),bridgePort:state.bridgePort,
        authMode:quota.authMode || null,error:quota.error || null,hasSubscriptionWindows:!!(quota.primary || quota.secondary),
        updatedAt:quota.updatedAt,quotaNote:quota.quotaNote || null,
        nativeBusy:state.sessions.filter(row => row.chatgptTransport === 'silent' && ['running','sending'].includes(row.chatgptNativeState)).length,
        viewportFits:Math.abs(innerWidth * devicePixelRatio - native.width) <= 3 && Math.abs(innerHeight * devicePixelRatio - native.height) <= 3};
    }, !before);
    if (!before) {
      assert.equal(snapshot.authMode, 'apiKey');
      assert.equal(snapshot.error, null);
      assert.equal(snapshot.hasSubscriptionWindows, false);
      assert.equal(snapshot.viewportFits, true);
      const previous = JSON.parse(fs.readFileSync(path.join(output, 'live-before.json'), 'utf8'));
      const currentIds = previous.source === 'store'
        ? JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/sessions.json'), 'utf8')).sessions.map(row => row.id)
        : snapshot.sessionIds;
      assert.ok(previous.sessionIds.every(id => currentIds.includes(id)), 'all previous sessions are preserved');
      snapshot.preservedSessionCount = previous.sessionIds.length;
      await page.waitForFunction(() => document.querySelector('.linger-quota__summary')?.textContent === 'API Key');
    }
    fs.mkdirSync(output, {recursive:true});
    fs.writeFileSync(path.join(output, before ? 'live-before.json' : 'live-after.json'), JSON.stringify(snapshot, null, 2));
    const {sessionIds, ...report} = snapshot;
    console.log(JSON.stringify({ok:true,stage:before?'before':'after',sessionCount:sessionIds.length,...report,modelCalls:0}));
  } finally { browser.disconnect(); }
})().catch(error => {console.error(error);process.exitCode=1;});
