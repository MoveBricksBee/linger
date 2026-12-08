// Exercise the actual draft reporter with slow/failing network responses.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const source = fs.readFileSync(process.env.LINGER_MOBILE_APP || path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
const helperStart = source.indexOf('function lingerMobileAcceptBusyDraftReport(');
const helperEnd = source.indexOf('\n}', helperStart) + 2;
const start = source.indexOf('  const busyDraftReported = new Map();');
const end = source.indexOf('\n  function paintBusySheet()', start);
assert.ok(helperStart > 0 && start > 0 && end > start);
const settle = () => new Promise(resolve => setImmediate(resolve));

function fixture() {
  const calls = [], composerDrafts = new Map();
  const report = vm.runInNewContext(source.slice(helperStart, helperEnd) + '\n' + source.slice(start, end) + '\nreportBusyDraft', {
    composerDrafts,
    api: (route, body) => new Promise((resolve, reject) => calls.push({ route, body, resolve, reject })),
    lingerMobileAcceptBusyDraftReport: undefined,
  });
  return { calls, set(id, text = '', images = []) {
    composerDrafts.set(id, { text, images }); report(id);
  } };
}

test('180 input events during a slow response send one draft-state request', async () => {
  const f = fixture();
  for (let i = 0; i < 180; i++) f.set('chat', 'question ' + i);
  assert.equal(f.calls.length, 1, 'Typing while the first response is pending must coalesce');
  assert.equal(f.calls[0].route, '/api/busy-auto');
  assert.equal(f.calls[0].body.draft, true);
  f.calls[0].resolve({ ok: true }); await settle();
  for (let i = 0; i < 180; i++) f.set('chat', 'more text ' + i);
  assert.equal(f.calls.length, 1, 'Text changes do not change the has-draft state');
});

test('changes during an in-flight report settle to the latest draft state in order', async () => {
  const f = fixture();
  f.set('chat', 'question'); f.set('chat', ''); f.set('chat', 'changed'); f.set('chat', '');
  assert.equal(f.calls.length, 1);
  f.calls[0].resolve({ ok: true }); await settle();
  assert.equal(f.calls.length, 2);
  assert.equal(f.calls[1].body.draft, false);
  assert.equal(f.calls[1].body.draftSeq, f.calls[0].body.draftSeq + 1);
  f.set('chat', '', [{ data: 'image' }]); f.set('chat', 'latest');
  assert.equal(f.calls.length, 2);
  f.calls[1].resolve({ ok: true }); await settle();
  assert.equal(f.calls.length, 3);
  assert.equal(f.calls[2].body.draft, true);
  f.calls[2].resolve({ ok: true }); await settle();
  f.set('chat', 'still editing');
  assert.equal(f.calls.length, 3);
});

test('failed draft reports release the pending slot without a retry loop', async () => {
  const f = fixture();
  f.set('chat', 'question');
  f.calls[0].reject(Error('offline')); await settle();
  assert.equal(f.calls.length, 1);
  f.set('chat', 'edited');
  assert.equal(f.calls.length, 2);
  f.calls[1].resolve({ ok: false }); await settle();
  assert.equal(f.calls.length, 2);
  f.set('chat', 'retry after editing');
  assert.equal(f.calls.length, 3);
  f.calls[2].resolve({ ok: true }); await settle();
});

test('draft reports for different sessions do not block or overwrite each other', async () => {
  const f = fixture();
  f.set('a', 'one'); f.set('b', 'two'); f.set('a', '');
  assert.equal(f.calls.length, 2);
  f.calls[1].resolve({ ok: true }); await settle();
  f.set('b', 'still two'); assert.equal(f.calls.length, 2);
  f.calls[0].resolve({ ok: true }); await settle();
  assert.equal(f.calls.length, 3);
  assert.equal(f.calls[2].body.draftSessionId, 'a');
  assert.equal(f.calls[2].body.draft, false);
  f.calls[2].resolve({ ok: true }); await settle();
});
