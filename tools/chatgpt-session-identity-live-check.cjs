// Read-only check of persisted identity, phone API and the actual mobile list.
// Does not submit prompts, change models or print tokens/conversation contents.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

(async () => {
  const thread = process.argv[2];
  assert.match(thread || '', /^[a-f0-9-]{36}$/i, 'Pass the exact desktop thread UUID');
  const data = path.join(process.env.APPDATA, 'com.linger.app');
  const stored = JSON.parse(fs.readFileSync(path.join(data, 'sessions.json'), 'utf8'));
  const matches = stored.sessions.filter(s => s.platform === 'chatgpt' && s.chatgptThreadId === thread);
  assert.equal(matches.length, 1, 'One persisted row per exact thread');
  const session = matches[0];
  const aliases = session.chatgptSessionAliases || [];
  assert.ok(aliases.length >= 1, 'Old transport keys remain mapped');
  assert.ok(aliases.every(id => !stored.sessions.some(s => s.id === id)), 'Alias rows have been removed');
  let retainedMessages = 0;
  if (process.argv[3]) {
    const before = JSON.parse(fs.readFileSync(path.resolve(process.argv[3]), 'utf8'));
    const originals = before.sessions.filter(s => s.id === session.id || aliases.includes(s.id));
    assert.ok(originals.length >= 2, 'Baseline contains the original separate rows');
    for (const row of originals) for (const message of row.messages) {
      assert.ok(session.messages.some(m => m.role === message.role &&
        ((m.id === message.id && m.body === message.body) ||
          (m.role === 'user' && m.chatgptUserItemId && m.chatgptUserItemId === message.chatgptUserItemId &&
            m.body.trim() === message.body.trim()))), 'Original message retained or exact tagged user echo deduplicated');
      retainedMessages++;
    }
    const edited = originals.find(s => s.chatgptPendingModelOptions === true);
    if (edited) for (const [key, value] of Object.entries(edited).filter(([key]) => key.startsWith('preferred'))) {
      assert.equal(session[key], value, 'Latest user preference retained: ' + key);
    }
  }
  const settings = JSON.parse(fs.readFileSync(path.join(data, 'settings.json'), 'utf8'));
  const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
  const auth = encodeURIComponent(settings.mobileSyncToken);
  const api = await fetch(origin + '/api/state?k=' + auth + '&view=' + encodeURIComponent(session.id),
    { signal: AbortSignal.timeout(30000) });
  assert.ok(api.ok);
  const state = await api.json();
  assert.equal(state.sessions.filter(s => s.id === session.id || aliases.includes(s.id)).length, 1);
  assert.equal(state.activeSession.id, session.id);
  assert.equal(state.activeSession.messages.length, session.messages.length);
  for (const message of session.messages) {
    assert.ok(state.activeSession.messages.some(m => m.id === message.id && m.body === message.body),
      'Phone API preserves each merged message');
  }
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  try {
    const page = await browser.newPage();
    const errors = [], sends = [];
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', request => {
      if (request.method() === 'POST' && ['/api/reply', '/api/chatgpt/create'].includes(new URL(request.url()).pathname)) sends.push(true);
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded', timeout: 30000 });
    const check = async () => {
      await page.waitForFunction(id => [...document.querySelectorAll('.session-item')].some(row => row.dataset.sessionId === id), { timeout: 30000 }, session.id);
      const ids = await page.$$eval('.session-item', rows => rows.map(row => row.dataset.sessionId));
      assert.equal(ids.filter(id => id === session.id || aliases.includes(id)).length, 1, 'Mobile renders one row for the conversation');
    };
    await check();
    await page.reload({ waitUntil: 'domcontentloaded' });
    await check();
    assert.deepEqual(errors, []);
    assert.deepEqual(sends, []);
    await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).scrollIntoView({ block: 'center' }), session.id);
    const output = path.join(__dirname, '../.linger-recon/duplicate-session-mobile.png');
    await page.screenshot({ path: output, fullPage: false });
    console.log(JSON.stringify({ ok: true, persistedRows: 1, phoneRows: 1, aliases: aliases.length,
      messages: session.messages.length, baselineMessagesVerified: retainedMessages,
      reloadVerified: true, promptsSent: sends.length, pageErrors: errors.length }));
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error.message); process.exitCode = 1; });
