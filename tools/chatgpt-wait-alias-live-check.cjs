// Read-only regression: exact-thread consolidation, wait retention and mobile filters.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const [thread, kept, baseline] = process.argv.slice(2);
assert.ok(thread && kept && baseline, 'Pass thread UUID, surviving session ID and baseline directory');
const root = path.join(process.env.APPDATA, 'com.linger.app');
const read = file => JSON.parse(fs.readFileSync(file, 'utf8'));
const before = read(path.join(baseline, 'sessions.json'));
const oldRows = before.sessions.filter(s => s.chatgptThreadId === thread || s.pageThreadId === thread);
const prior = oldRows.find(s => s.id === kept);
assert.ok(prior && oldRows.length > 1, 'Baseline contains the original duplicate rows');
const originalState = read(path.join(baseline, 'state.json'));
const targetWasWaiting = oldRows.some(row => originalState.waitSnapshot.sessionFronts[row.id]);
// A user can answer another chat between the snapshot and app restart. Exact
// rollout delivery receipts distinguish those consumed waits from lost waits.
const deliveryFile = path.join(baseline, 'delivered-waits.json');
const deliveries = fs.existsSync(deliveryFile) ? read(deliveryFile) : [];
const delivered = request => deliveries.some(receipt => receipt.requestId === request
  && receipt.kind === 'user_reply' && Date.parse(receipt.deliveredAt) >= originalState.ts && receipt.textChars > 0);
const settings = read(path.join(root, 'settings.json'));
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  let rows, state;
  const deadline = Date.now() + 60000;
  for (;;) {
    rows = read(path.join(root, 'sessions.json')).sessions.filter(s => s.chatgptThreadId === thread || s.pageThreadId === thread);
    try {
      const response = await fetch(origin + '/api/state?k=' + auth + '&view=' + encodeURIComponent(kept), { signal: AbortSignal.timeout(2000) });
      state = response.ok ? await response.json() : null;
    } catch { state = null; }
    const ready = state && Object.entries(originalState.waitSnapshot.sessionFronts).every(([id, front]) => {
      if (delivered(front.requestId)) return true;
      const target = oldRows.some(row => row.id === id) ? kept : id;
      const current = state.waitSnapshot?.sessionFronts?.[target];
      return current?.requestId === front.requestId && current.parked === false;
    });
    if (rows.length === 1 && ready) break;
    if (Date.now() > deadline) throw Error('Consolidated row and reconnected live wait did not become ready');
    await sleep(500);
  }
  const row = rows[0];
  assert.equal(row.id, kept);
  for (const [key, value] of Object.entries(prior).filter(([key]) => key.startsWith('preferred'))) {
    assert.deepEqual(row[key], value, 'Preference retained: ' + key);
  }
  let originalMessages = 0, deduplicatedUserEchoes = 0;
  for (const source of oldRows) for (const message of source.messages) {
    const exact = row.messages.some(m => m.id === message.id && m.role === message.role && m.body === message.body);
    if (!exact) {
      assert.equal(message.role, 'user', 'All assistant messages survive verbatim');
      assert.ok(row.messages.some(m => m.role === 'user' && m.body.trim() === message.body.trim()
        && Math.abs(m.ts - message.ts) <= 60000
        && (!message.chatgptUserItemId || m.chatgptUserItemId === message.chatgptUserItemId)), 'Only a confirmed user echo is deduplicated');
      deduplicatedUserEchoes++;
    }
    originalMessages++;
  }
  const ids = new Set(oldRows.map(s => s.id));
  assert.equal(state.sessions.filter(s => ids.has(s.id)).length, 1);
  const targetStatus = state.waitSnapshot.sessionRuntimeStatuses[kept]?.status || 'offline';
  assert.equal(targetStatus, targetWasWaiting ? 'waitingUser' : 'offline');
  for (const id of ids) if (id !== kept) {
    assert.ok(row.chatgptSessionAliases.includes(id), 'Old session key remains an alias');
    assert.equal(state.waitSnapshot.sessionRuntimeStatuses[id], undefined, 'No stale alias status');
    assert.equal(state.waitSnapshot.sessionFronts[id], undefined, 'Wait migrated from old key');
  }
  let retainedWaits = 0, normallyDeliveredWaits = 0;
  for (const [id, front] of Object.entries(originalState.waitSnapshot.sessionFronts)) {
    if (delivered(front.requestId)) { normallyDeliveredWaits++; continue; }
    const target = ids.has(id) ? kept : id;
    assert.equal(state.waitSnapshot.sessionFronts[target]?.requestId, front.requestId, 'Original waiting request retained');
    assert.equal(state.waitSnapshot.sessionFronts[target]?.parked, false, 'Reply channel reconnected');
    retainedWaits++;
  }
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  const errors = [], sends = [];
  let visibleRows;
  try {
    const page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && ['/api/reply', '/api/chatgpt/create'].includes(new URL(request.url()).pathname)) sends.push(true);
    });
    // This is a separate browser fixture, never the native WebView.
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => {
      localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt');
      localStorage.setItem('linger.mobile.statusFilter.v1', 'all');
    });
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(id => [...document.querySelectorAll('.session-item')].some(n => n.dataset.sessionId === id), { timeout: 30000 }, kept);
    visibleRows = await page.$$eval('.session-item', (nodes, oldIds) => nodes.filter(n => oldIds.includes(n.dataset.sessionId)).length, [...ids]);
    assert.equal(visibleRows, 1, 'One mobile row for the thread');
    const text = await page.$$eval('.session-item', (nodes, id) => nodes.find(n => n.dataset.sessionId === id)?.innerText, kept);
    const rowClass = await page.$$eval('.session-item', (nodes, id) => nodes.find(n => n.dataset.sessionId === id)?.className, kept);
    assert.match(rowClass, targetWasWaiting ? /is-waiting/ : /is-offline/);
    assert.doesNotMatch(text, /回复中/);
    await page.$$eval('.session-item', (nodes, id) => nodes.find(n => n.dataset.sessionId === id).scrollIntoView({ block: 'center' }), kept);
    await page.screenshot({ path: path.join(baseline, 'mobile-after.png') });
    await page.click('#status-filter [data-status="waitingUser"]');
    await page.waitForFunction((id, waiting) => [...document.querySelectorAll('.session-item')].some(n => n.dataset.sessionId === id) === waiting, {}, kept, targetWasWaiting);
    await page.click('#status-filter [data-status="replying"]');
    await page.waitForFunction(oldIds => ![...document.querySelectorAll('.session-item')].some(n => oldIds.includes(n.dataset.sessionId)), {}, [...ids]);
    assert.deepEqual(errors, []);
    assert.deepEqual(sends, []);
  } finally { await browser.close(); }
  const report = { ok: true, originalRows: oldRows.length, currentRows: rows.length,
    originalMessages, retainedMessages: row.messages.length, deduplicatedUserEchoes,
    retainedWaits, normallyDeliveredWaits, targetStatus, mobileRows: visibleRows,
    waitingFilterMatchesCurrentWait: true, replyingFilterExcludesThread: true,
    pageErrors: errors.length, promptsSent: sends.length };
  fs.writeFileSync(path.join(baseline, 'verification.json'), JSON.stringify(report, null, 2));
  console.log(JSON.stringify(report));
})().catch(error => { console.error(error.message.replace(/([?&#]k=)[^&#\s]+/g, '$1[redacted]')); process.exitCode = 1; });
