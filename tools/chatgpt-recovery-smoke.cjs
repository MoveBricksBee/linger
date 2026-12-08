'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const source = fs.readFileSync(require('node:path').join(__dirname,
  '../src-tauri/src/platforms/chatgpt_recovery.js'), 'utf8');
const thread = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';
const draft = '11111111-2222-3333-4444-555555555555';
function row(local, props, host = 'local') {
  const attrs = { 'data-app-action-sidebar-thread-id': local,
    'data-app-action-sidebar-thread-title': 'Running chat',
    'data-app-action-sidebar-thread-host-id': host };
  return { getAttribute: key => attrs[key] || null,
    __reactFiberFixture: props.reduceRight((parent, memoizedProps) =>
      ({ memoizedProps, return: parent }), null) };
}
async function read(nodes, inspect = async () => ({})) {
  const recover = vm.runInNewContext(source, { document: { querySelectorAll: () => nodes } });
  return JSON.parse(JSON.stringify(await recover(inspect)));
}

(async () => {
  const active = row('local:client-new-thread:' + draft, [
    { statusState: { type: 'loading' } }, { conversationId: thread, displayCwd: 'C:/project' }]);
  assert.deepEqual((await read([active])).threads, [
    { id: thread, clientThreadId: 'local:client-new-thread:' + draft,
      cwd: 'C:/project', state: 'loading', title: 'Running chat' }]);
  assert.equal((await read([row('local:client-new-thread:' + draft, [])])).threads.length, 0,
    'Never import the temporary sidebar UUID as a real thread');
  assert.equal((await read([row('local:' + thread, [{statusState:{type:'loading'}}], 'remote')])).threads.length, 0);
  assert.equal((await read([row('local:' + thread, [])])).threads[0].state, '',
    'Missing status remains unknown');
  assert.equal((await read([row('local:' + thread, [{statusState:{type:'idle'}}])])).threads[0].state, 'idle');
  assert.equal((await read([row('local:' + thread, [])])).threads[0].clientThreadId, 'local:' + thread,
    'Preserve the exact sidebar key without manufacturing a provisional key');
  const inspected = [];
  const completed = await read([active, active], async id => {
    inspected.push(id);
    return { state: 'idle', turnId: 'completed-turn' };
  });
  assert.deepEqual(completed.threads.map(row => row.clientThreadId),
    ['local:client-new-thread:' + draft, 'local:client-new-thread:' + draft]);
  assert.deepEqual(inspected, [thread], 'Duplicate loading rows share one read of the exact native thread');
  assert.ok(completed.threads.every(row => row.nativeIdleAt > 0), 'Terminal proof overrides the stale sidebar badge');
  const noTurn = await read([active], async () => ({ state: 'idle' }));
  assert.equal(noTurn.threads[0].nativeIdleAt, undefined, 'An unproven terminal turn keeps the loading evidence');
  console.log(JSON.stringify({ok:true, checks:10, promptsSent:0}));
})().catch(error => { console.error(error); process.exitCode = 1; });
