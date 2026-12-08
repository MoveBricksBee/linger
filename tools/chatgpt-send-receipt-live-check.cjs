// Read-only CDP transport regression: the renderer task intentionally outlives
// the old 15s socket timeout. No editor access and no model prompts.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_send_receipt.js'), 'utf8');
const key = 'transport-probe-' + Date.now();
const background = process.argv.includes('--background');
(async () => {
  const started = Date.now();
  const run = background ? `async control => {
    for (let step = 0; step < 5; step++) await control.pause();
    return { ok: true, probe: true, hidden: document.hidden };
  }` : `async () => {
    await new Promise(resolve => setTimeout(resolve, 16000));
    return { ok: true, probe: true };
  }`;
  const start = await evaluate(`${source}({ key: ${JSON.stringify(key)}, action: 'start', run: ${run} })`);
  assert.equal(start.state, 'pending');
  const startLatencyMs = Date.now() - started;
  assert.ok(startLatencyMs < 5000, 'Starting the task must not wait for its async completion');
  let result;
  while (Date.now() - started < 30000) {
    await new Promise(resolve => setTimeout(resolve, background ? 50 : 500));
    result = await evaluate(`${source}({ key: ${JSON.stringify(key)} })`);
    if (result.state === 'done') break;
  }
  assert.equal(result.state, 'done');
  assert.equal(result.result.ok, true);
  await evaluate(`window.__lingerChatgptSendReceipts.delete(${JSON.stringify(key)})`);
  console.log(JSON.stringify({ ok: true, startLatencyMs, taskDurationMs: Date.now() - started,
    oldSocketTimeoutExceeded: !background, background: result.result.hidden, promptsSent: 0 }));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
