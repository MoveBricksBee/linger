// Read only: verify a desktop user item reached persisted, desktop and phone
// state before a Linger wait. Does not send a prompt or change active selection.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  const thread = process.argv[2];
  assert.match(thread || '', /^[a-f0-9-]{36}$/i, 'Pass a real desktop thread UUID');
  const data = path.join(process.env.APPDATA, 'com.linger.app');
  const settings = JSON.parse(fs.readFileSync(path.join(data, 'settings.json'), 'utf8'));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const auth = encodeURIComponent(settings.mobileSyncToken);
  const deadline = Date.now() + 30000;
  let session;
  while (Date.now() < deadline) {
    const sessions = JSON.parse(fs.readFileSync(path.join(data, 'sessions.json'), 'utf8')).sessions;
    const hits = sessions.filter(s => s.platform === 'chatgpt' && s.chatgptThreadId === thread);
    assert.ok(hits.length <= 1, 'Exact binding has no duplicate sessions');
    session = hits[0];
    if (session?.messages.some(m => m.role === 'user' && m.chatgptUserItemId)) break;
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  assert.ok(session, 'Desktop conversation is registered');
  const imported = session.messages.filter(m => m.role === 'user' && m.chatgptUserItemId);
  assert.ok(imported.length, 'Native desktop user item is persisted');
  assert.equal(new Set(imported.map(m => m.chatgptUserItemId)).size, imported.length);
  assert.equal(session.workspace_source, 'authoritative');
  const response = await fetch(origin + '/api/state?k=' + auth + '&view=' + encodeURIComponent(session.id),
    { signal: AbortSignal.timeout(15000) });
  assert.ok(response.ok);
  const phone = await response.json();
  const row = phone.sessions.find(s => s.id === session.id);
  assert.ok(row, 'Phone list includes the imported conversation');
  assert.equal(row.workspace, session.workspace);
  assert.equal(row.workspaceSource, 'authoritative');
  assert.equal(phone.activeSession?.id, session.id);
  for (const user of imported) {
    assert.ok(phone.activeSession.messages.some(m => m.role === 'user' && m.id === user.id && m.body === user.body),
      'Phone conversation includes the native user message');
  }
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:9336', defaultViewport: null });
  try {
    const page = (await browser.pages()).find(p => /^(http:\/\/tauri\.localhost|tauri:\/\/localhost)\/$/.test(p.url()));
    assert.ok(page, 'Linger desktop main page is available');
    const desktop = await page.evaluate(() => window.__TAURI_INTERNALS__.invoke('linger_list_session_workspaces'));
    const pc = desktop.find(s => s.id === session.id);
    assert.ok(pc, 'Desktop list includes the imported conversation');
    assert.equal(pc.workspace, session.workspace);
    const pending = phone.waitSnapshot?.sessionQueueCounts?.[session.id] || 0;
    console.log(JSON.stringify({ ok: true, session: session.id, importedUserItems: imported.length,
      pendingWaits: pending, verifiedBeforeFirstWait: pending === 0 && !session.messages.some(m => m.role === 'assistant'),
      runtimeStatus: phone.waitSnapshot?.sessionRuntimeStatuses?.[session.id]?.status,
      desktopAndPhoneGrouped: true, modelPromptsSent: 0 }));
  } finally { browser.disconnect(); }
})().catch(error => {
  console.error(error.message.replace(/([?&#]k=)[^&#\s]+/g, '$1[redacted]'));
  process.exitCode = 1;
});
