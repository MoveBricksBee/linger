// Read-only desktop/phone identity audit. Never sends prompts or changes the
// native WebView viewport; select the backend by bridgePort, not page URL.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(process.env.LINGER_PUPPETEER_PATH || path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const data = process.env.LINGER_DATA_DIR || path.join(process.env.APPDATA, 'com.linger.app');
const port = Number(fs.readFileSync(process.env.LINGER_BRIDGE_PORT_FILE || path.join(process.env.USERPROFILE, '.cursor/linger-bridge.port'), 'utf8').trim());
const outArg = process.argv.indexOf('--output');
const output = outArg < 0 ? path.join(root, '.linger-recon/session-completion-20261104/live-verification.json') : path.resolve(process.argv[outArg + 1]);
function audit(sessions, wait) {
  const rows = sessions.filter(s => s.platform === 'chatgpt');
  const ids = new Set(sessions.map(s => s.id)), threads = new Map();
  for (const row of rows) {
    const thread = row.chatgptThreadId || row.pageThreadId;
    if (thread) {
      assert.ok(!threads.has(thread), 'One row per exact thread: ' + thread);
      threads.set(thread, row.id);
    }
    for (const alias of row.chatgptSessionAliases || []) {
      assert.ok(!ids.has(alias), 'Transport alias cannot remain a separate row: ' + alias);
      assert.ok(!wait.sessionFronts?.[alias], 'No queued wait on a removed alias');
      assert.notEqual(wait.sessionRuntimeStatuses?.[alias]?.status, 'replying', 'No ghost replying alias');
    }
    if (wait.sessionFronts?.[row.id]) {
      assert.equal(wait.sessionRuntimeStatuses[row.id]?.status, 'waitingUser', 'A pending reply cannot still be replying');
    }
  }
  return { rows: rows.length, boundThreads: threads.size,
    waiting: rows.filter(row => wait.sessionFronts?.[row.id]).map(row => row.id).sort() };
}
(async () => {
  const browser = await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + (process.env.LINGER_CDP_PORT || 9336), defaultViewport: null });
  let desktop;
  try {
    for (const page of await browser.pages()) {
      const url = new URL(page.url());
      if (url.origin !== 'http://tauri.localhost'
          || !['/', '/index.html', '/reply-toast.html'].includes(url.pathname)) continue;
      const state = await page.evaluate(async () => {
        if (!window.__TAURI_INTERNALS__?.invoke) return null;
        const state = await window.__TAURI_INTERNALS__.invoke('get_state');
        return { bridgePort: state.bridgePort, waitSnapshot: state.waitSnapshot,
          activeSilent: state.sessions.filter(row => row.chatgptTransport === 'silent' && state.composerLive?.[row.id]?.generating)
            .map(row => ({ id: row.id, connection: row.chatgptNativeConnection, ownerKind: row.chatgptNativeReceipt?.ownerKind,
              waiting: !!state.waitSnapshot?.sessionFronts?.[row.id] })),
          sessions: state.sessions.map(({ messages, ...row }) => ({ ...row, messageCount: messages?.length || 0 })) };
      }).catch(() => null);
      if (state?.bridgePort === port) { desktop = state; break; }
    }
    assert.ok(desktop, 'Find the intended desktop backend by bridgePort');
  } finally { await browser.disconnect(); }
  const settings = JSON.parse(fs.readFileSync(path.join(data, 'settings.json'), 'utf8'));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const connection = await fetch(origin + '/api/connection?k=' + encodeURIComponent(settings.mobileSyncToken), { signal: AbortSignal.timeout(10000) });
  assert.ok(connection.ok, 'Read the current phone workspace binding');
  const metadata = await connection.json();
  const query = new URLSearchParams({ k: settings.mobileSyncToken, workspaceId: metadata.workspaceId, generation: metadata.generation });
  const response = await fetch(origin + '/api/state?' + query, { signal: AbortSignal.timeout(20000) });
  assert.ok(response.ok, 'Phone state endpoint is available');
  const phone = await response.json();
  const stored = JSON.parse(fs.readFileSync(path.join(data, 'sessions.json'), 'utf8'));
  // Phone list summaries omit native bindings. Join only those identity fields
  // by exact row ID, then audit the actual phone rows and runtime statuses.
  const bindings = new Map(stored.sessions.map(row => [row.id, {
    chatgptThreadId: row.chatgptThreadId, pageThreadId: row.pageThreadId,
    chatgptSessionAliases: row.chatgptSessionAliases,
  }]));
  const pc = audit(desktop.sessions, desktop.waitSnapshot);
  const mobile = audit(phone.sessions.map(row => ({ ...bindings.get(row.id), ...row })), phone.waitSnapshot);
  const persisted = audit(stored.sessions, { sessionFronts: {}, sessionRuntimeStatuses: {} });
  assert.equal(pc.rows, mobile.rows, 'Desktop and phone publish the same conversation rows');
  assert.equal(pc.boundThreads, mobile.boundThreads);
  assert.equal(pc.boundThreads, persisted.boundThreads);
  assert.deepEqual(pc.waiting, mobile.waiting, 'Desktop and phone agree on waiting conversations');
  const report = { ok: true, checkedAt: new Date().toISOString(), bridgePort: port,
    desktop: pc, phone: mobile, persisted, activeSilent: desktop.activeSilent,
    promptsSent: 0, nativeViewportChanged: false };
  fs.mkdirSync(path.dirname(output), { recursive: true });
  fs.writeFileSync(output, JSON.stringify(report, null, 2));
  console.log(JSON.stringify(report));
})().catch(error => { console.error(error.message.replace(/([?&#]k=)[^&#\s]+/g, '$1[redacted]')); process.exitCode = 1; });
