// Read-only comparison of real desktop running tasks and Linger's published list.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const dir = path.join(process.env.APPDATA, 'com.linger.app');
const settings = JSON.parse(fs.readFileSync(path.join(dir, 'settings.json'), 'utf8'));
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_recovery.js'), 'utf8');
const lifecycle = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_lifecycle_ui.js'), 'utf8');
(async () => {
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9334', defaultViewport: null });
  try {
    const page = (await browser.pages()).find(p => p.url() === 'app://-/index.html');
    assert.ok(page, 'Official desktop main window is open');
    const snapshot = await page.evaluate(`(${source})(thread => (${lifecycle})({stopThread: thread}))`);
    const persisted = JSON.parse(fs.readFileSync(path.join(dir, 'sessions.json'), 'utf8'));
    const response = await fetch('http://127.0.0.1:' + settings.mobileSyncPort + '/api/state?k=' +
      encodeURIComponent(settings.mobileSyncToken), { signal: AbortSignal.timeout(10000) });
    assert.equal(response.status, 200);
    const state = await response.json();
    const same = (s, thread) => s.id === 'chatgpt-' + thread ||
      (s.platform === 'chatgpt' && [s.chatgptThreadId, s.pageThreadId].includes(thread));
    const expected = snapshot.threads.filter(t => t.state === 'loading' && !t.nativeIdleAt &&
      !persisted.deletedSessions.some(d => same(d.session || d, t.id)));
    const result = expected.map(thread => {
      const matches = persisted.sessions.filter(s => same(s, thread.id));
      assert.equal(matches.length, 1, 'One persisted binding per running task: ' + thread.title);
      const session = matches[0];
      assert.ok(state.sessions.some(s => s.id === session.id), 'Published in live session list');
      const runtime = state.waitSnapshot.sessionRuntimeStatuses[session.id]?.status;
      assert.ok(['replying', 'waitingUser'].includes(runtime), 'Live state follows running/waiting: ' + thread.title);
      assert.ok(session.workspace && session.workspace_source === 'authoritative', 'Project is restored');
      return { threadId: thread.id, sessionId: session.id, status: runtime };
    });
    assert.ok(result.length, 'At least one real task checked');
    console.log(JSON.stringify({ ok: true, checked: result.length, sessions: result, promptsSent: 0 }, null, 2));
  } finally { browser.disconnect(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
