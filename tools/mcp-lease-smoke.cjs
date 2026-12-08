// Run the shipped MCP implementation with virtual timers; no real app or files.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { EventEmitter } = require('node:events');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/resources/mcp/linger_mcp_bridge.js'), 'utf8');

function fixture(client, env = {}) {
  const timers = new Set();
  const stdin = new EventEmitter();
  stdin.resume = () => {};
  const socket = new EventEmitter();
  socket.unref = () => {};
  const context = vm.createContext({
    Buffer,
    require(name) {
      if (name === 'fs') return { readFileSync: () => '1', statSync: () => ({ isDirectory: () => true }) };
      if (name === 'net') return { connect: () => socket };
      return require(name);
    },
    process: { env, pid: 123, cwd: () => '/fixture', stdin,
      stdout: { write() {} }, stderr: { write() {} } },
    setTimeout(callback, ms) { const timer = { callback, ms }; timers.add(timer); return timer; },
    clearTimeout(timer) { timers.delete(timer); },
    setInterval() { return { unref() {} }; },
    clearInterval() {},
  });
  vm.runInContext(source, context);
  context.clientName = client;
  vm.runInContext('handleInitialize({clientInfo: {name: clientName}})', context);
  return { context, timers, lease: () => vm.runInContext('callLeaseMs()', context) };
}

(async () => {
  // Codex's default 60s and the observed desktop 300s cap must both be safe.
  for (const [client, env] of [
    ['codex-mcp-client', {}], ['ChatGPT', {}],
    ['unknown', { LINGER_CLIENT_ENGINE: 'chatgpt' }],
  ]) {
    const f = fixture(client, env);
    assert.equal(f.lease(), 45000);
    assert.ok(f.lease() < 60000 && f.lease() < 300000);
  }
  assert.equal(fixture('Cursor').lease(), 55 * 60000);
  assert.equal(fixture('grok-cli', { LINGER_CLIENT_ENGINE: 'chatgpt' }).lease(), 55 * 60000);
  assert.equal(fixture('codex', { LINGER_CALL_LEASE_MS: '1234' }).lease(), 1234);
  for (const invalid of ['0', '-1', 'NaN', '']) {
    assert.equal(fixture('codex', { LINGER_CALL_LEASE_MS: invalid }).lease(), 45000);
  }

  // Exercise the actual attach -> timer -> handback -> parked reply -> reattach
  // path. One WaitLink survives; the reply goes to the renewed call exactly once.
  const f = fixture('codex-mcp-client');
  const schema = JSON.parse(vm.runInContext('JSON.stringify(TOOL_DEFINITION.inputSchema)', f.context));
  assert.deepEqual(schema.required, ['message', 'followups']);
  const followupInstructions = schema.properties.followups.description;
  assert.ok(followupInstructions.includes('including completed work'));
  assert.ok(followupInstructions.includes('concrete verification'));
  assert.ok(followupInstructions.includes('Use followups: [] only'));
  assert.ok(vm.runInContext('CHATGPT_WAIT_INSTRUCTIONS', f.context).includes(followupInstructions));
  assert.ok(vm.runInContext('TOOL_DEFINITION.description', f.context).includes(followupInstructions));
  // Inspect the real outgoing wait frame without connecting to the desktop.
  vm.runInContext('WaitLink.prototype.attachSocket = function () {}', f.context);
  const contextual = vm.runInContext(`WaitLink.open({sessionId:'mcp-7-1',
    followups:['检查本轮参数','运行推荐回归测试']}, 'answer')`, f.context);
  assert.deepEqual(Array.from(contextual.waitFrame.payload.followups), ['检查本轮参数', '运行推荐回归测试']);
  assert.equal(contextual.hello.payload.decisionProtocolVersion,1);assert.equal(contextual.hello.payload.bridgeVersion,'0.2.0');
  const notifications=[];f.context.process.stdout.write=line=>notifications.push(JSON.parse(line));
  vm.runInContext(`handleNotification({method:'notifications/initialized'});handleNotification({method:'notifications/initialized'});`,f.context);
  assert.equal(notifications.filter(n=>n.method==='notifications/tools/list_changed').length,1,'Reconnected clients refresh cached tool schemas once');
  const empty = vm.runInContext(`WaitLink.open({sessionId:'mcp-7-2',followups:[]}, 'done')`, f.context);
  assert.deepEqual(Array.from(empty.waitFrame.payload.followups), []);
  const link = vm.runInContext(`new WaitLink({requestId: 'r1', sessionId: 's1',
    pinned: true, message: 'answer', progressTotalMs: 0})`, f.context);
  const entry = {};
  const initial = link.attach(entry);
  const leaseTimer = [...f.timers].find(timer => timer.ms === 45000);
  assert.ok(leaseTimer, 'armLease must use the client-specific timeout');
  leaseTimer.callback();
  const handback = await initial;
  assert.equal(handback.renew, true);
  assert.equal(handback.sessionId, 's1');
  assert.equal(entry.cancel, null);
  link.onFrame({ type: 'resolve', requestId: 'r1', payload: { text: 'follow-up arrived', sessionId: 's1' } });
  const reply = await link.reattach('answer', {});
  assert.equal(reply.text, 'follow-up arrived');
  assert.equal(reply.sessionId, 's1');
  assert.equal(link.parked, null);

  // Every ChatGPT delivery must tell the agent to send the NEXT answer back
  // through Linger, including already pinned conversations (no binding hint).
  assert.ok(vm.runInContext(`handleInitialize({clientInfo: {name: 'codex'}}).instructions`, f.context)
    .includes('A plain final response is not delivered'));
  vm.runInContext(`waitForUserInput = async () => ({requestId: 'r2', sessionId: 'mcp-7-1',
    text: 'Who are you?', images: []})`, f.context);
  const delivered = await vm.runInContext(`callTool({name: 'wait_for_user_input',
    arguments: {message: 'previous answer', sessionId: 'mcp-7-1'}}, {})`, f.context);
  assert.equal(delivered.content[0].text, 'Who are you?');
  assert.equal(delivered.structuredContent.text, 'Who are you?');
  assert.ok(delivered.content.at(-1).text.includes('mcp-7-1'));
  assert.ok(delivered.content.at(-1).text.includes('complete NEW answer'));
  assert.ok(delivered.content.at(-1).text.includes(followupInstructions));
  assert.ok(!delivered.content.some(item => item.text.includes('auto-bound')));
  vm.runInContext(`waitForUserInput = async () => ({requestId: 'r3', sessionId: 'mcp-7-1',
    text: '__WAIT_SUPERSEDED__', images: []})`, f.context);
  const replaced = await vm.runInContext(`callTool({name: 'wait_for_user_input',
    arguments: {message: 'previous answer', sessionId: 'mcp-7-1'}}, {})`, f.context);
  assert.equal(replaced.content.length, 1);
  console.log('MCP lease checks passed: client timeouts, override, renewal, and reply during reattach.');
})().catch(error => { console.error(error); process.exitCode = 1; });
