// Execute the shipped selection handler against every client capability.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const app = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
const start = app.indexOf('  let lingerOnBatchStopSelected = () => {');
const end = app.indexOf('  let _0x4cf9c4 = ', start);
assert.ok(start >= 0 && end > start, 'Missing shipped batch stop handler');
const helperStart = app.indexOf('function lingerSessionStoppable(');
const helperEnd = app.indexOf('\n}',helperStart)+2;
const busyLine = app.split('\n').find(line=>line.trimStart().startsWith('let lingerBusyIdsForClient ='));
assert.ok(helperStart>=0&&busyLine,'Missing current-client stop helpers');
const shipped = app.slice(helperStart,helperEnd)+'\n'+busyLine+'\n'+app.slice(start, end) + '\nthis.runStop = lingerOnBatchStopSelected;';

function fixture(rows, pending = false) {
  const calls = [], toasts = [], confirmations = [];
  const context = {
    lingerBatchStopPending: { value: pending },
    _0x5eac9a: { value: new Set(rows.map(row => row.id)) },
    _0x584f5d: { sessions: rows },
    lingerClientSessions: { value: rows },
    _0x520f13: { session_runtime_statuses: Object.fromEntries(rows.map(row => [row.id, { status: row.status }])), fetchState: async()=>{} },
    lingerSessionIsGrokBot: session => session.platform === 'grok-bot',
    _0x2d81b3: (...args) => toasts.push(args),
    _0x4ba30c: (title, message, confirm) => confirmations.push(confirm),
    lingerStopSessions: async ids => { calls.push(Array.from(ids)); return { stopped: ids }; },
    lingerToastStopBatch: () => {},
  };
  vm.runInNewContext(shipped, context);
  return { context, calls, toasts, confirmations };
}

test('selected replying Bot is stopped, waiting and idle Bot are excluded, other clients keep their capabilities', async () => {
  const rows = [
    { id: 'bot-reply', platform: 'grok-bot', status: 'replying' },
    { id: 'bot-wait', platform: 'grok-bot', status: 'waitingUser' },
    { id: 'bot-idle', platform: 'grok-bot', status: 'idleOnline' },
    ...['cursor', 'grok', 'chatgpt', 'claude', 'kiro', 'antigravity'].flatMap(platform => [
      { id: platform + '-reply', platform, status: 'replying' },
      { id: platform + '-wait', platform, status: 'waitingUser' },
      { id: platform + '-idle', platform, status: 'idleOnline' },
    ]),
  ];
  const f = fixture(rows);
  f.context.runStop();
  assert.equal(f.confirmations.length, 1);
  assert.deepEqual(f.calls, [], 'Selection first requests confirmation');
  await f.confirmations[0]();
  assert.deepEqual(f.calls, [rows.filter(row => row.status === 'replying'
    || (row.platform !== 'grok-bot' && row.status === 'waitingUser')).map(row => row.id)]);
  assert.equal(f.context.lingerBatchStopPending.value, false);
});

test('idle or waiting Bot selection produces no stop call and pending batch cannot be submitted twice', () => {
  for (const pending of [false, true]) {
    const f = fixture([
      { id: 'bot-wait', platform: 'grok-bot', status: 'waitingUser' },
      { id: 'bot-idle', platform: 'grok-bot', status: 'idleOnline' },
    ], pending);
    f.context.runStop();
    assert.deepEqual(f.calls, []);
    assert.deepEqual(f.confirmations, []);
    assert.equal(f.toasts.length, pending ? 0 : 1);
  }
});
