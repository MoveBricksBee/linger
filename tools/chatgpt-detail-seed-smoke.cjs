'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), vm = require('node:vm');
const context = vm.createContext({ setTimeout, clearTimeout });
vm.runInContext(fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-chatgpt-mirror.js'), 'utf8'), context);
const api = context.lingerChatgptMirror, wait = async condition => {
  const end = Date.now() + 5000;
  while (!condition()) { if (Date.now() > end) throw Error('seed deadline'); await new Promise(resolve => setTimeout(resolve, 5)); }
};
const text = '执行说明🦅e\u0301'.repeat(6000);
const row = (id, value = text) => ({ bubbleId: 'codex-item-' + id, kind: 'text', label: '回复', detail: value,
  revision: 'r-' + id, _fullRevision: 'r-' + id, sequence: id, facet: { type: 'chatgpt', activity: 'text' } });
const snapshot = (cursor = 20, generation = 'seed-one', steps = [row(1), row(2)]) => ({ composerId: 'chatgpt-seed',
  archiveSnapshot: true, cursor, sourceGeneration: generation, totalSteps: steps.length, steps, order: steps.map(row => row.bubbleId) });
(async () => {
  let delayed, requests = [], latest;
  const feed = { openId: { value: 'chatgpt-seed' } };
  const transport = query => {
    requests.push(query); assert.equal(query.kind, 'native', 'A full seed must not fetch every text body');
    return new Promise(resolve => { delayed = resolve; });
  };
  const publish = value => { latest = value; };
  latest = api.completeFeed(feed, snapshot(), transport, publish);
  assert.equal(latest.steps.length, 2); assert.equal(latest.steps[0].detail, text);
  assert.equal(latest.completeness.loading, false); assert.equal(latest.completeness.canonical, true);
  await wait(() => delayed);
  assert.equal(requests[0].since, 20, 'First follow-up reads only changes since the supplied snapshot');
  // A more recent history response overtakes the already-running delta read.
  latest = api.completeFeed(feed, snapshot(30, 'seed-one', [row(1), row(2), row(3)]), transport, publish);
  delayed({ steps: [], totalSteps: 1, cursor: 21, sourceGeneration: 'seed-one', reset: true });
  await wait(() => !feed.chatgptComplete.busy);
  assert.equal(latest.steps.length, 3, 'An old in-flight index cannot replace the newer supplied snapshot');
  assert.equal(feed.chatgptComplete.cursor, 30);
  latest = api.completeFeed(feed, snapshot(20), transport, publish);
  assert.equal(latest.steps.length, 3, 'An older history response cannot shrink the loaded index');
  latest = api.completeFeed(feed, { composerId: 'chatgpt-seed', steps: [row(1)], totalSteps: 1 }, transport, publish);
  assert.equal(latest.steps.length, 3, 'Bounded live replay cannot evict canonical history');
  feed.openId.value = ''; clearTimeout(feed.chatgptComplete.timer);
  const cached = { ...latest, archiveSnapshot: true, cursor: latest.completeness.cursor };
  const reentry = { openId: { value: 'chatgpt-seed' } };
  const restored = api.completeFeed(reentry, cached, transport, () => {});
  assert.equal(restored.steps.length, 3); assert.equal(restored.completeness.loading, false);
  reentry.openId.value = ''; clearTimeout(reentry.chatgptComplete.timer);
  const changed = { openId: { value: 'chatgpt-seed' } };
  let replacement = api.completeFeed(changed, snapshot(), transport, () => {});
  replacement = api.completeFeed(changed, snapshot(1, 'replacement-source', [row(10, '新的来源')]), transport, () => {});
  assert.equal(replacement.steps.length, 1); assert.equal(replacement.steps[0].detail, '新的来源');
  changed.openId.value = ''; clearTimeout(changed.chatgptComplete.timer);
  console.log('PASS: synchronous complete seed, Unicode text, incremental cursor, in-flight/older response isolation, bounded replay, cached re-entry and source replacement');
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
