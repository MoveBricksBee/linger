'use strict';
// Read-only, opt-in acceptance against the intended running desktop backend.
// Usage: node tools/chatgpt-projectless-identity-live-check.cjs THREAD BASELINE [CDP_PORT|none]
// `none` explicitly skips native WebView checks for releases without a CDP listener.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  const [thread, baselinePath, debugPort = '9337'] = process.argv.slice(2);
  assert.match(thread || '', /^[a-f0-9-]{36}$/i);
  const dataRoot = path.join(process.env.APPDATA, 'com.linger.app');
  const baseline = JSON.parse(fs.readFileSync(path.resolve(baselinePath), 'utf8'));
  const stored = JSON.parse(fs.readFileSync(path.join(dataRoot, 'sessions.json'), 'utf8'));
  const rows = stored.sessions.filter(s => s.platform === 'chatgpt' && s.chatgptThreadId === thread);
  assert.equal(rows.length, 1, 'One persisted row for the exact desktop thread');
  const session = rows[0];
  const aliases = new Set(session.chatgptSessionAliases || []);
  assert.ok(aliases.has('chatgpt-' + thread), 'Discovered desktop identity remains an alias');
  assert.ok([session.id, ...aliases].some(id => /^mcp-\d+-\d+$/.test(id)), 'Temporary identity remains bound');
  assert.ok(!session.workspace, 'A home chat does not gain a project');
  assert.ok([...aliases].every(id => !stored.sessions.some(s => s.id === id)), 'No separate alias rows');
  const originals = baseline.sessions.filter(s => s.id === session.id || aliases.has(s.id));
  assert.ok(originals.length >= 2, 'Baseline proves the original split');
  let verifiedMessages = 0;
  for (const row of originals) for (const message of row.messages || []) {
    assert.ok(session.messages.some(existing => existing.role === message.role &&
      ((existing.id === message.id && existing.body === message.body) ||
        (message.role === 'user' && existing.body.trim() === message.body.trim() &&
          Math.abs(existing.ts - message.ts) <= 60000))), 'Original message retained: ' + message.id);
    verifiedMessages++;
  }
  const expectedPort = JSON.parse(fs.readFileSync(path.join(dataRoot, 'instance-release.json'), 'utf8')).port;
  const browser = debugPort === 'none' ? null : await puppeteer.connect({ browserURL: 'http://127.0.0.1:' + debugPort, defaultViewport: null });
  let desktopRows = null, renderedRelatedRows = null;
  try {
    if (browser) {
      let page;
      for (const candidate of await browser.pages()) {
        if (await candidate.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('get_state')).bridgePort).catch(() => 0) === expectedPort) {
          page = candidate;
          break;
        }
      }
      assert.ok(page, 'Select the native page by backend bridgePort');
      const state = await page.evaluate(async () => window.__TAURI_INTERNALS__.invoke('get_state'));
      desktopRows = state.sessions.filter(s => s.id === session.id || aliases.has(s.id));
      assert.equal(desktopRows.length, 1, 'Desktop backend exposes one conversation');
      const renderedIds = await page.$$eval('[data-session-id]', elements => [...new Set(
        elements.filter(el => el.getClientRects().length).map(el => el.dataset.sessionId))]);
      renderedRelatedRows = renderedIds.filter(id => id === session.id || aliases.has(id)).length;
      assert.ok(renderedRelatedRows <= 1, 'The visible list contains no separate alias rows');
    }
    const settings = JSON.parse(fs.readFileSync(path.join(dataRoot, 'settings.json'), 'utf8'));
    const url = new URL('http://127.0.0.1:' + settings.mobileSyncPort + '/api/state');
    url.searchParams.set('k', settings.mobileSyncToken);
    url.searchParams.set('view', session.id);
    const connectionUrl = new URL('/api/connection', url);
    connectionUrl.searchParams.set('k', settings.mobileSyncToken);
    const connectionResponse = await fetch(connectionUrl, { signal: AbortSignal.timeout(30000) });
    assert.ok(connectionResponse.ok, 'Read the current authenticated workspace scope');
    const connection = await connectionResponse.json();
    if (connection.workspaceId) {
      url.searchParams.set('workspaceId', connection.workspaceId);
      url.searchParams.set('generation', connection.generation);
    }
    const response = await fetch(url, { signal: AbortSignal.timeout(30000) });
    assert.ok(response.ok, 'Phone API remains available (HTTP ' + response.status + ')');
    const phone = await response.json();
    assert.equal(phone.sessions.filter(s => s.id === session.id || aliases.has(s.id)).length, 1);
    assert.equal(phone.activeSession.id, session.id);
    for (const message of session.messages) {
      assert.ok(phone.activeSession.messages.some(m => m.id === message.id && m.body === message.body),
        'Phone preserves merged message: ' + message.id);
    }
    console.log(JSON.stringify({ ok: true, thread, sessionId: session.id, persistedRows: rows.length,
      desktopProbeSkipped: !browser, desktopRows: desktopRows?.length ?? null, renderedRelatedRows, phoneRows: 1, aliases: aliases.size,
      baselineMessagesVerified: verifiedMessages, mergedMessages: session.messages.length, workspace: null }));
  } finally { browser?.disconnect(); }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
