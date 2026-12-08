// Read-only verification of an interrupted desktop thread and both Linger views.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { mainPage } = require('./desktop-cdp.cjs');

(async () => {
  const thread = process.argv[2];
  assert.match(thread || '', /^[a-f0-9-]{36}$/i);
  const page = await mainPage();
  let desktop;
  try {
    desktop = await page.evaluate(`(async () => {
      const state = await window.__TAURI_INTERNALS__.invoke('get_state');
      const thread = ${JSON.stringify(thread)};
      const rows = state.sessions.filter(s => [s.chatgptThreadId, s.pageThreadId].includes(thread));
      const statuses = state.waitSnapshot.sessionRuntimeStatuses || {};
      const runs = await window.__TAURI_INTERNALS__.invoke('workflow_runs');
      return { sessions: state.sessions.length, bridgeConnected: state.bridgeConnected,
        chatMounted: !!document.querySelector('.linger-ui-composer__editable'),
        activeWorkflowRuns: runs.filter(r => ['running','starting','stopping'].includes(r.status)).length,
        targets: rows.map(s => ({id: s.id, messages: s.messages.length,
          status: statuses[s.id]?.status || 'offline'})) };
    })()`);
  } finally { page.close(); }
  assert.ok(desktop.targets.length, 'The exact native thread has a Linger binding');
  assert.ok(desktop.targets.every(s => s.status === 'offline'), 'Interrupted thread is offline on desktop');
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const response = await fetch('http://127.0.0.1:' + settings.mobileSyncPort + '/api/state?k=' +
    encodeURIComponent(settings.mobileSyncToken), { signal: AbortSignal.timeout(10000) });
  assert.equal(response.status, 200);
  const phone = await response.json();
  const mobile = desktop.targets.map(s => ({id: s.id,
    present: phone.sessions.some(row => row.id === s.id),
    status: phone.waitSnapshot?.sessionRuntimeStatuses?.[s.id]?.status || 'offline'}));
  assert.ok(mobile.every(s => s.present && s.status === 'offline'), 'Interrupted thread is offline on phone');
  const report = {ok: true, desktop, mobile, submittedMessages: 0};
  if (process.argv[3]) fs.writeFileSync(process.argv[3], JSON.stringify(report, null, 2));
  console.log(JSON.stringify(report));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
