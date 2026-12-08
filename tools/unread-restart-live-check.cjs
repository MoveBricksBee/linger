// Read-only pre/post process-restart comparison; sends no model messages.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { mainPage } = require('./desktop-cdp.cjs');
(async () => {
  const [mode, report, baseline] = process.argv.slice(2);
  assert.ok(['capture', 'verify'].includes(mode) && report);
  let page, state;
  const deadline = Date.now() + 45000;
  try {
    while (Date.now() < deadline) {
      try {
        page = await mainPage();
        state = await page.evaluate(`(async () => {
          const s = await window.__TAURI_INTERNALS__.invoke('get_state');
          const runs = await window.__TAURI_INTERNALS__.invoke('workflow_runs');
          if (!document.querySelector('.linger-ui-sidebar') || !s.bridgeConnected) return null;
          return {
            since: Object.fromEntries(Object.entries(s.waitSnapshot.sessionRuntimeStatuses || {})
              .filter(([,v]) => v.status === 'waitingUser').map(([id,v]) => [id,v.since])),
            read: JSON.parse(localStorage.getItem('linger.sidebar.readReplies.v1') || '{}'),
            unread: JSON.parse(localStorage.getItem('linger.sidebar.unread.v1') || '[]'),
            sessions: s.sessions.map(row => ({id:row.id,thread:row.chatgptThreadId || row.pageThreadId || '',
              lastAssistant: row.messages.filter(m => m.role === 'assistant').at(-1)?.id,
              userIds: row.messages.filter(m => m.role === 'user').map(m => m.id)})),
            activeWorkflowRuns: runs.filter(r => ['starting','running','stopping'].includes(r.status)).length,
            unsentDraft: [...document.querySelectorAll('.linger-ui-main textarea')].some(el => el.value.trim()),
            bootAt: performance.timeOrigin
          };
        })()`);
        if (state) break;
      } catch (error) {
        if (Date.now() >= deadline) throw error;
      } finally { page?.close(); page = null; }
      await new Promise(resolve => setTimeout(resolve, 250));
    }
    assert.ok(state, 'Desktop bridge is ready');
    const waits = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/waits.json'), 'utf8'));
    state.waits = waits.waits.map(row => ({sessionId:row.sessionId,requestId:row.requestId,readSince:row.readSince}));
    let sameWaits = 0, readSessions = 0;
    if (mode === 'verify') {
      assert.ok(baseline);
      const before = JSON.parse(fs.readFileSync(baseline, 'utf8'));
      for (const old of before.waits) {
        const row = state.waits.find(row => row.sessionId === old.sessionId && row.requestId === old.requestId);
        if (!row || !state.since[row.sessionId]) continue; // Truly completed/replaced waits may disappear.
        const minted = /^mcp-wait-(\d{13})-.+$/.exec(old.requestId);
        const expected = old.readSince || (minted ? Number(minted[1]) : before.since[row.sessionId]);
        assert.equal(state.since[row.sessionId], expected, 'Unchanged wait retains/migrates phone read identity: ' + row.sessionId);
        assert.ok(state.since[row.sessionId] <= before.since[row.sessionId], 'Restoring an old wait cannot advance its unread clock');
        assert.equal(row.readSince, expected, 'Stable read clock is persisted: ' + row.sessionId);
        sameWaits++;
      }
      assert.ok(sameWaits > 0, 'At least one real pending wait survived the restart');
      for (const [id, ids] of Object.entries(before.read)) {
        assert.ok(ids.every(messageId => state.read[id]?.includes(messageId)), 'Read ledger survives restart: ' + id);
      }
      for (const old of before.sessions) {
        const row = state.sessions.find(row => row.id === old.id);
        assert.ok(row && row.thread === old.thread, 'Session and exact thread binding retained: ' + old.id);
        assert.ok(old.userIds.every(id => row.userIds.includes(id)), 'Existing user messages retained');
        if (!before.unread.includes(old.id) && row.lastAssistant === old.lastAssistant) {
          assert.ok(!state.unread.includes(old.id), 'Unchanged read desktop session does not become unread: ' + old.id);
          readSessions++;
        }
      }
    }
    fs.writeFileSync(path.resolve(report), JSON.stringify({...state, ok:true}, null, 2));
    console.log(JSON.stringify({ok:true, sessions:state.sessions.length, waits:state.waits.length, sameWaits,
      readSessions, unread:state.unread.length, activeWorkflowRuns:state.activeWorkflowRuns,
      unsentDraft:state.unsentDraft, promptsSent:0}));
  } finally { page?.close(); }
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
