// Boundary checks for the shipped PC recovery code; no clients or user storage.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
function extract(name) {
  let start = source.indexOf('function ' + name + '(');
  assert.ok(start >= 0, name);
  if (source.slice(start - 6, start) === 'async ') start -= 6;
  const open = source.indexOf('{', start);
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === '{') depth++;
    if (source[i] === '}' && --depth === 0) return source.slice(start, i + 1);
  }
  throw Error('Unclosed function ' + name);
}
function fixture() {
  const values = new Map(), timers = new Map();
  let now = 100000, serial = 0;
  const context = vm.createContext({
    Date: { now: () => now },
    localStorage: { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) },
    setTimeout: (fn, ms) => { timers.set(++serial, { fn, ms }); return serial; },
    clearTimeout: id => timers.delete(id),
  });
  vm.runInContext(['lingerReadGrokModelPref', 'lingerChatgptModelBinding', 'lingerChatgptModelPreferenceKey',
    'lingerRememberChatgptSessionModel', 'lingerRestoreChatgptSessionModel', 'lingerPreserveChatgptModel',
    'lingerReadChatgptModel'].map(extract).join('\n'), context);
  return { context, values, timers, advance: ms => { now += ms; } };
}
const own = { id: 'a', chatgptThreadId: 'thread-a' };
const snapshot = { engine: 'chatgpt', model: 'sol', modelLabel: 'Sol', effort: 'high', effortLabel: '高',
  serviceTier: 'priority', source: 'recorded', applied: true, pending: true, modelSelectionDisabled: true,
  threadId: 'thread-a', models: [{ id: 'sol' }], params: [{ id: 'serviceTier', value: 'priority' }] };
const key = 'linger.chatgpt.sessionModels.v1';

test('reload evidence belongs to the exact session, binding and preferences', () => {
  const { context: c, values } = fixture();
  c.lingerRememberChatgptSessionModel(own, snapshot);
  const row = JSON.parse(values.get(key))[0];
  for (const field of ['applied', 'pending', 'threadId', 'models', 'modelSelectionDisabled']) assert.equal(row[field], undefined);
  const restored = c.lingerRestoreChatgptSessionModel(own, []);
  assert.equal(restored.model, 'sol'); assert.equal(restored.serviceTier, 'priority');
  assert.equal(restored.applied, false); assert.equal(restored.pending, false);
  assert.equal(restored.source, 'remembered');
  assert.equal(c.lingerRestoreChatgptSessionModel({ id: 'b', chatgptThreadId: 'thread-a' }, []), null);
  assert.equal(c.lingerRestoreChatgptSessionModel({ ...own, chatgptThreadId: 'thread-b' }, []), null);
  assert.equal(c.lingerRestoreChatgptSessionModel({ ...own, preferredModel: 'other' }, []), null);
  assert.equal(c.lingerRestoreChatgptSessionModel({ ...own, preferredServiceTier: 'standard' }, []), null);
  assert.equal(c.lingerChatgptModelPreferenceKey({ id: 'a', extra: { chatgptThreadId: 'thread-a' } }),
    c.lingerChatgptModelPreferenceKey(own), 'Flat and nested wire metadata identify the same thread');
});

test('expired, future, malformed and unavailable storage fails safely', () => {
  const f = fixture(), c = f.context;
  c.lingerRememberChatgptSessionModel(own, snapshot);
  const saved = f.values.get(key);
  f.advance(7 * 24 * 60 * 60 * 1000);
  assert.equal(c.lingerRestoreChatgptSessionModel(own, []), null);
  f.advance(-8 * 24 * 60 * 60 * 1000);
  assert.equal(c.lingerRestoreChatgptSessionModel(own, []), null);
  for (const value of ['broken', '{}', '[null]', JSON.stringify([{ ...JSON.parse(saved)[0], model: {} }])]) {
    f.values.set(key, value);
    assert.equal(c.lingerRestoreChatgptSessionModel(own, []), null);
  }
  c.localStorage.getItem = () => { throw Error('Storage blocked'); };
  assert.equal(c.lingerRestoreChatgptSessionModel(own, []), null);
  assert.doesNotThrow(() => c.lingerRememberChatgptSessionModel(own, snapshot));
});

test('display history stays bounded and an empty refresh cannot renew stale evidence', () => {
  const { context: c, values } = fixture();
  for (let i = 0; i < 120; i++) c.lingerRememberChatgptSessionModel({ id: 'session-' + i }, snapshot);
  assert.equal(JSON.parse(values.get(key)).length, 100);
  c.lingerRememberChatgptSessionModel(own, snapshot);
  const before = values.get(key);
  c.lingerRememberChatgptSessionModel(own, { ...snapshot, model: '' });
  c.lingerRememberChatgptSessionModel(own, { ...snapshot, source: 'remembered' });
  c.lingerRememberChatgptSessionModel(own, { ...snapshot, engine: 'grok' });
  assert.equal(values.get(key), before);
});

test('an empty directory keeps own evidence without claiming live application', () => {
  const { context: c } = fixture();
  const directory = [{ id: 'new' }];
  const merged = c.lingerPreserveChatgptModel(snapshot, { engine: 'chatgpt', models: directory,
    source: 'native', model: '', modelSelectionDisabled: true, applied: true });
  assert.equal(merged.model, 'sol'); assert.equal(merged.effort, 'high');
  assert.equal(merged.params[0].value, 'priority'); assert.equal(merged.models, directory);
  assert.equal(merged.source, 'remembered'); assert.equal(merged.applied, false);
  assert.equal(merged.modelSelectionDisabled, undefined);
  const fresh = c.lingerPreserveChatgptModel(null, { engine: 'chatgpt', model: '', models: directory });
  assert.equal(fresh.model, '', 'Capabilities cannot invent a model');
  const changed = c.lingerPreserveChatgptModel(snapshot, { engine: 'chatgpt', model: 'other', effort: '', models: [] });
  assert.equal(changed.model, 'other'); assert.equal(changed.serviceTier, undefined);
});

test('a stalled read times out, frees its timer and ignores late completion', async () => {
  const { context: c, timers } = fixture();
  let resolve;
  const read = c.lingerReadChatgptModel(() => new Promise(done => { resolve = done; }));
  await Promise.resolve();
  const timeout = [...timers.values()][0];
  assert.equal(timeout.ms, 12000);
  const rejected = assert.rejects(read, /超时/);
  timeout.fn(); await rejected;
  assert.equal(timers.size, 0);
  resolve(snapshot); await Promise.resolve();
  assert.equal(await c.lingerReadChatgptModel(() => 'healthy'), 'healthy');
  assert.equal(timers.size, 0);
  await assert.rejects(c.lingerReadChatgptModel(() => { throw Error('offline'); }), /offline/);
  assert.equal(timers.size, 0);
});

test('background refresh respects hidden windows, due time, saves, inflight reads and teardown', () => {
  let reads = 0, cleanup;
  const events = new Map(), intervals = new Set();
  const c = vm.createContext({
    _0x4fde18: { active_session_id: 'a' }, lingerActiveSession: { value: { platform: 'chatgpt' } },
    lingerSessionIsChatgpt: session => session.platform === 'chatgpt',
    lingerChatgptModelRequests: new Map(), lingerChatgptModelSaves: new Map(),
    lingerChatgptModelDisposed: false, lingerGrokLoadToken: 0, lingerChatgptRefreshDue: 200,
    document: { hidden: false, addEventListener: (name, fn) => events.set(name, fn), removeEventListener: name => events.delete(name) },
    window: { addEventListener: (name, fn) => events.set(name, fn), removeEventListener: name => events.delete(name) },
    setInterval: fn => { intervals.add(fn); return fn; }, clearInterval: fn => intervals.delete(fn),
    Date: { now: () => 100 }, lingerLoadGrokModel: () => { reads++; }, _0x259d4f: fn => { cleanup = fn; },
  });
  const start = source.indexOf('    function lingerRefreshChatgptModel(');
  const end = source.indexOf('    function lingerDraftParamPayload(', start);
  assert.ok(start >= 0 && end > start);
  vm.runInContext(source.slice(start, end), c);
  const tick = [...intervals][0];
  tick(); assert.equal(reads, 0);
  events.get('focus')({}); assert.equal(reads, 1);
  c.document.hidden = true; events.get('online')({}); assert.equal(reads, 1);
  c.document.hidden = false;
  c.lingerChatgptModelRequests.set('a', {}); events.get('focus')({}); assert.equal(reads, 1);
  c.lingerChatgptModelRequests.clear(); c.lingerChatgptModelSaves.set('a', {});
  events.get('focus')({}); assert.equal(reads, 1);
  c.lingerChatgptModelSaves.clear(); c.lingerActiveSession.value.platform = 'cursor';
  events.get('focus')({}); assert.equal(reads, 1);
  c.lingerActiveSession.value.platform = 'chatgpt'; c.lingerChatgptRefreshDue = 0;
  tick(); assert.equal(reads, 2);
  cleanup(); assert.equal(intervals.size, 0); assert.equal(events.size, 0);
  tick(); assert.equal(reads, 2);
});
