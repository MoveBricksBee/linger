// Read-only check: compare the live phone mirror with visible events in the
// exact persisted thread. No prompts, account data, tokens or text are printed.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));

const root = process.env.CODEX_HOME || path.join(process.env.USERPROFILE, '.codex');
const data = path.join(process.env.APPDATA, 'com.linger.app');
const settings = JSON.parse(fs.readFileSync(path.join(data, 'settings.json'), 'utf8'));
const sessions = JSON.parse(fs.readFileSync(path.join(data, 'sessions.json'), 'utf8')).sessions;
const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
const auth = encodeURIComponent(settings.mobileSyncToken);
const waitTool = name => /(?:^|[.:])(?:sleep|wait_for_user_input)$/.test(name) || name.endsWith('__wait_for_user_input');
const waitOnlyScript = script => {
  let found = false;
  for (const match of script.matchAll(/tools/g)) {
    const before = script[match.index - 1] || '';
    const after = script[match.index + 5] || '';
    if (/[A-Za-z0-9_$]/.test(before) || /[A-Za-z0-9_$]/.test(after)) continue;
    const call = script.slice(match.index + 5).match(/^\s*\.\s*([A-Za-z0-9_]*)\s*\(/);
    if (!call || !waitTool(call[1])) return false;
    found = true;
  }
  return found;
};
let checkStage = 'load';

function expectedWindow(id) {
  const session = sessions.find(s => s.id === id);
  assert.ok(session, 'Requested session exists');
  const thread = session.chatgptThreadId || session.extra?.chatgptThreadId;
  assert.ok(thread, 'Session has an exact thread binding');
  const files = ['sessions', 'archived_sessions'].flatMap(dir => {
    const base = path.join(root, dir);
    return fs.existsSync(base) ? fs.readdirSync(base, { recursive: true })
      .filter(file => file.endsWith(thread + '.jsonl')).map(file => path.join(base, file)) : [];
  });
  assert.equal(files.length, 1, 'Exactly one matching rollout exists');
  const rows = new Map();
  const remember = (id, at) => { if (!rows.has(id)) rows.set(id, at); };
  for (const line of fs.readFileSync(files[0], 'utf8').split('\n')) {
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    const p = record.payload || {};
    if (record.type === 'response_item' && ['function_call', 'custom_tool_call'].includes(p.type)
        && !waitTool(p.name || '') && !(p.name === 'exec' && waitOnlyScript(p.input || p.arguments || ''))
        && p.call_id) remember('codex-call-' + p.call_id, record.timestamp);
    if (record.type !== 'event_msg' || !['item_started', 'item_completed'].includes(p.type)) continue;
    const i = p.item || {};
    const visible = ['AgentMessage', 'CommandExecution', 'FileChange', 'ImageView'].includes(i.type)
      || (i.type === 'McpToolCall' && !waitTool(i.tool || ''))
      || (i.type === 'Extension' && i.kind && !waitTool(i.kind));
    if (visible && i.id) remember('codex-item-' + i.id, record.timestamp);
  }
  return [...rows].sort((a, b) => a[1].localeCompare(b[1]) || (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))
    .slice(-200).map(([id]) => id);
}

(async () => {
  const ids = process.argv.slice(2);
  assert.ok(ids.length, 'Pass one or more existing ChatGPT session IDs');
  checkStage = 'wait for local server';
  const deadline = Date.now() + 120000;
  for (;;) {
    try {
      const response = await fetch(origin + '/api/state?k=' + auth, { signal: AbortSignal.timeout(2000) });
      if (response.ok) break;
    } catch {}
    if (Date.now() >= deadline) throw Error('Local mobile server did not become ready');
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
  checkStage = 'load phone';
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe', headless: true });
  try {
    const page = await browser.newPage();
    const errors = [], sends = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('request', r => {
      if (r.method() === 'POST' && ['/api/reply', '/api/chatgpt/create'].includes(new URL(r.url()).pathname)) sends.push(r.url());
    });
    await page.setViewport({ width: 390, height: 844, isMobile: true });
    await page.evaluateOnNewDocument(() => localStorage.setItem('linger.mobile.clientEngine.v1', 'chatgpt'));
    await page.goto(origin + '/#k=' + auth, { waitUntil: 'domcontentloaded' });
    const results = [];
    for (const id of ids) {
      const expected = expectedWindow(id);
      checkStage = 'find session row';
      await page.waitForFunction(id => Array.from(document.querySelectorAll('.session-item')).some(row => row.dataset.sessionId === id), {}, id);
      await page.$$eval('.session-item', (rows, id) => rows.find(row => row.dataset.sessionId === id).click(), id);
      checkStage = 'read in-chat execution';
      await page.waitForSelector('#chat-screen:not([hidden])');
      assert.equal(await page.$('#mirror-btn, #mirror-sheet'), null);
      checkStage = 'compare rollout steps';
      try {
        await page.waitForFunction(async ({ id, auth, expected }) => {
          const s = await (await fetch('/api/mirror/get?k=' + auth + '&composerId=' + encodeURIComponent(id))).json();
          return expected.every(id => s.order?.includes(id));
        }, { timeout: 30000 }, { id, auth, expected });
      } catch {
        const s = await (await fetch(origin + '/api/mirror/get?k=' + auth + '&composerId=' + encodeURIComponent(id))).json();
        fs.writeFileSync(path.join(__dirname, '../.linger-recon/mirror-live-mismatch.json'), JSON.stringify({
          expected, actual: s.order, missing: expected.filter(id => !s.order?.includes(id)),
          extra: (s.order || []).filter(id => !expected.includes(id)), error: s.error,
        }, null, 2));
        throw Error('Expected ' + expected.length + ' steps, missing ' + expected.filter(id => !s.order?.includes(id)).length);
      }
      const snapshot = await (await fetch(origin + '/api/mirror/get?k=' + auth + '&composerId=' + encodeURIComponent(id))).json();
      assert.equal(snapshot.steps.length, expected.length, 'All visible steps in the current window arrive');
      checkStage = 'render phone steps';
      try {
        await page.waitForFunction(expected => {
          for (const head of document.querySelectorAll('.turn-live:not([hidden]) .turn-live-head[aria-expanded="false"]:not(:disabled)')) head.click();
          const ids = new Set(Array.from(document.querySelectorAll('#chat-screen .turn-step'), row => row.dataset.stepId));
          return expected.every(id => ids.has(id));
        }, { timeout: 15000 }, expected);
      } catch {
        const ui = await page.evaluate(() => ({
          ids: Array.from(document.querySelectorAll('#chat-screen .turn-step'), row => row.dataset.stepId),
          hidden: document.getElementById('chat-screen').hidden,
          togglePresent: !!document.getElementById('mirror-toggle'),
          sync: document.getElementById('execution-sync-label').textContent,
        }));
        fs.writeFileSync(path.join(__dirname, '../.linger-recon/mirror-live-render-mismatch.json'), JSON.stringify({ expected, ui }, null, 2));
        throw Error('Expected ' + expected.length + ' rendered steps, got ' + ui.ids.length + ', hidden=' + ui.hidden + ', togglePresent=' + ui.togglePresent);
      }
      const renderedSteps = await page.$$eval('#chat-screen .turn-step', rows => rows.length);
      assert.ok(renderedSteps >= expected.length, 'The chat also retains earlier turns');
      results.push({ session: id, expectedSteps: expected.length, actualSteps: snapshot.steps.length, renderedSteps });
    }
    assert.deepEqual(errors, []);
    assert.deepEqual(sends, []);
    console.log(JSON.stringify({ ok: true, results, pageErrors: errors.length, modelPromptsSent: sends.length }));
  } finally { await browser.close(); }
})().catch(e => {
  console.error(checkStage + ': ' + e.message.replace(/([?&#]k=)[^&#\s]+/g, '$1[redacted]'));
  process.exitCode = 1;
});
