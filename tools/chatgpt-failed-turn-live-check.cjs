// Read-only deployment verification. Never sends, retries or stops a model turn.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { mainPage } = require('./desktop-cdp.cjs');
const hash = bytes => crypto.createHash('sha256').update(bytes).digest('hex');

(async () => {
  const [mode, snapshot, reportPath] = process.argv.slice(2);
  assert.ok(['before', 'after'].includes(mode) && snapshot && reportPath);
  let page;
  const deadline = Date.now() + 30000;
  while (!page) {
    try { page = await mainPage(); }
    catch (error) {
      if (Date.now() >= deadline) throw error;
      await new Promise(resolve => setTimeout(resolve, 250));
    }
  }
  let state;
  try {
    do {
      state = await page.evaluate(`(async () => {
        if (!window.__TAURI_INTERNALS__?.invoke) return {bridgeConnected:false, mounted:false};
        const s = await window.__TAURI_INTERNALS__.invoke('get_state');
        const runs = await window.__TAURI_INTERNALS__.invoke('workflow_runs');
        return { bridgeConnected: s.bridgeConnected,
          mounted: !!document.querySelector('.linger-ui-sidebar'),
          activeWorkflowRuns: runs.filter(r => ['running','starting','stopping'].includes(r.status)).length,
          sessions: s.sessions.map(row => ({ id: row.id, thread: row.chatgptThreadId || row.pageThreadId || '',
            userIds: row.messages.filter(m => m.role === 'user').map(m => m.id) })) };
      })()`);
      if (state.bridgeConnected && state.mounted) break;
      assert.ok(Date.now() < deadline, 'Bridge and desktop recover after restart');
      await new Promise(resolve => setTimeout(resolve, 250));
    } while (true);
    for (const asset of ['index.html', 'assets/AppShell-BD2qs8dX.js', 'assets/linger-sidebar.css']) {
      const bytes = await page.evaluate(`(async () => {
        const r = await fetch(${JSON.stringify('/' + asset)}, {cache:'no-store'});
        if (!r.ok) throw Error('desktop asset failed');
        return Array.from(new Uint8Array(await r.arrayBuffer()));
      })()`);
      assert.equal(hash(Buffer.from(bytes)), hash(fs.readFileSync(path.join(snapshot, 'frontend', asset))), asset);
    }
  } finally { page.close(); }
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  for (const asset of ['index.html', 'app.js', 'app.css']) {
    const response = await fetch('http://127.0.0.1:' + settings.mobileSyncPort + '/' + asset,
      {signal:AbortSignal.timeout(10000)});
    assert.ok(response.ok);
    assert.equal(hash(Buffer.from(await response.arrayBuffer())),
      hash(fs.readFileSync(path.join(snapshot, 'src-tauri/src/mobile/web', asset))), asset);
  }
  if (mode === 'after') {
    const before = JSON.parse(fs.readFileSync(reportPath.replace(/after\.json$/, 'before.json'), 'utf8'));
    for (const old of before.sessions) {
      const row = state.sessions.find(row => row.id === old.id);
      assert.ok(row, 'Existing session retained: ' + old.id);
      assert.equal(row.thread, old.thread, 'Exact thread binding retained');
      assert.ok(old.userIds.every(id => row.userIds.includes(id)), 'Existing user input retained');
    }
  }
  fs.writeFileSync(reportPath, JSON.stringify({...state, ok:true, promptsSent:0}, null, 2));
  console.log(JSON.stringify({ok:true, sessions:state.sessions.length, bridgeConnected:state.bridgeConnected,
    activeWorkflowRuns:state.activeWorkflowRuns, desktopAndMobileAssetsMatch:true, promptsSent:0}));
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
