// Shipped bridge + virtual timers. No production connection or model requests.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const {EventEmitter} = require('node:events');
const source = fs.readFileSync(process.argv[2] || path.join(__dirname,
  '../src-tauri/resources/mcp/linger_mcp_bridge.js'), 'utf8');
function fixture(client = 'codex', sessionId = 'chatgpt-original', answer = 'answer') {
  const stdin = new EventEmitter(); stdin.resume = () => {};
  const timers = new Set(), frames = [];
  const context = vm.createContext({Buffer, require(name) {
    if (name === 'fs') return {readFileSync: () => '1', statSync: () => ({isDirectory: () => true})};
    if (name === 'net') return {connect: () => {
      const socket = new EventEmitter(); socket.unref = () => {}; return socket;
    }};
    return require(name);
  }, process: {env: {}, pid: 123, cwd: () => '/fixture', stdin,
    stdout: {write() {}}, stderr: {write() {}}},
    setTimeout(fn, ms) {const t = {fn, ms}; timers.add(t); return t;},
    clearTimeout(t) {timers.delete(t);}, setInterval() {}, clearInterval() {}});
  vm.runInContext(source, context);
  vm.runInContext(`handleInitialize({clientInfo:{name:${JSON.stringify(client)}}});
    WaitLink.prototype.attachSocket = function() {};
    var link = WaitLink.open({sessionId:${JSON.stringify(sessionId)},followups:['inspect']}, ${JSON.stringify(answer)});`, context);
  const link = context.link;
  link.connected = true;
  const record = s => frames.push(JSON.parse(s));
  link.socket = {writable: true, write: record, destroy() {}, end: record};
  const payload = {requestId: link.requestId, sessionId: sessionId || 'antigravity-original',
    receiptId: 'intent-receipt', text: 'original follow-up', images: [{data:'pixels'}]};
  return {link, payload, frames, timers,
    registered: () => vm.runInContext('links.has(link.requestId)', context),
    linkCount: () => vm.runInContext('links.size', context),
    renewalInstruction: vm.runInContext('renewalInstruction', context),
    call: args => vm.runInContext('callTool', context)({name:'wait_for_user_input', arguments:args}, {})};
}
(async () => {
  // Reproduce the original failure in the legacy protocol: a successful socket
  // write parks the user reply while there is no MCP caller to receive it.
  const legacy = fixture();
  const legacyCall = legacy.link.attach({}); legacy.link.handBack(); await legacyCall;
  legacy.link.onFrame({type:'resolve', payload:legacy.payload});
  assert.equal(legacy.link.parked.value.text, 'original follow-up');

  const live = fixture();
  assert.equal(live.link.hello.payload.replyReceipts, true);
  const waiting = live.link.attach({});
  live.link.onFrame({type:'resolveChecked', payload:live.payload});
  const delivered = await waiting;
  assert.equal(delivered.text, 'original follow-up');
  assert.equal(delivered.images[0].data, 'pixels');
  assert.equal(live.frames.length, 1);
  assert.equal(live.frames[0].payload.accepted, true);
  assert.equal(live.link.parked, null);
  live.link.onFrame({type:'resolveChecked', payload:live.payload});
  assert.equal(live.frames.length, 1, 'one receipt and one result per wait');

  const stale = fixture();
  const oldCall = stale.link.attach({});
  stale.link.handBack(); // The exact 45s timeout path, without a wall-clock delay.
  assert.equal((await oldCall).text, '__TIMEOUT_RENEW__');
  stale.link.onFrame({type:'resolveChecked', payload:stale.payload});
  assert.equal(stale.frames.length, 1, 'detached caller must explicitly reject');
  assert.equal(stale.frames[0].payload.accepted, false);
  const lateRenewal = await stale.link.reattach('answer', {});
  assert.ok(lateRenewal.text.startsWith('__WAIT_SUPERSEDED__'));
  assert.ok(!JSON.stringify(lateRenewal).includes('original follow-up'));
  assert.equal(lateRenewal.images.length, 0, 'no image may reach the retired call');

  const abandoned = fixture();
  const abandonedCall = abandoned.link.attach({}); abandoned.link.handBack(); await abandonedCall;
  abandoned.link.onFrame({type:'resolveChecked', payload:abandoned.payload});
  abandoned.link.graceExpired();
  assert.equal(abandoned.registered(), false, 'retired sentinel must not leak a permanently parked link');

  const renewed = fixture();
  const first = renewed.link.attach({}); renewed.link.handBack(); await first;
  const second = renewed.link.reattach('answer', {});
  renewed.link.onFrame({type:'resolveChecked', payload:{...renewed.payload, requestId:'wrong'}});
  assert.deepEqual(renewed.frames.map(frame => frame.type), ['waitRenew']);
  renewed.link.onFrame({type:'resolveChecked', payload:renewed.payload});
  assert.equal((await second).text, 'original follow-up');
  assert.equal(renewed.frames[1].payload.accepted, true);

  const answer = 'A long Markdown answer with a table.\n'.repeat(180);
  const antigravity = fixture('Antigravity', '', answer);
  const initial = antigravity.link.attach({});
  antigravity.link.handBack();
  const handback = await initial;
  const retry = {renewalId:handback.renewalId, message:'', followups:[]};
  const instruction = antigravity.renewalInstruction(handback);
  assert.ok(instruction.startsWith('__TIMEOUT_RENEW__'));
  assert.ok(instruction.includes(JSON.stringify(retry)));
  assert.ok(!instruction.includes(answer));
  assert.equal((await antigravity.call({...retry, sessionId:'antigravity-other'})).isError, true);
  const resumed = antigravity.call(retry);
  assert.equal((await antigravity.call(retry)).isError, true, 'an attached wait cannot be resumed twice');
  antigravity.link.handBack();
  const renewedResult = await resumed;
  const next = renewedResult.structuredContent;
  assert.ok(renewedResult.content[0].text.includes(next.renewalId));
  assert.notEqual(next.renewalId, retry.renewalId);
  assert.equal((await antigravity.call(retry)).isError, true, 'a previous lease cannot resume the current wait');
  const changed = antigravity.call({...retry, renewalId:next.renewalId, message:answer.replace('table', 'list')});
  assert.equal(antigravity.linkCount(), 1);
  assert.deepEqual(antigravity.frames.map(frame => frame.type), ['waitRenew', 'waitRenew']);
  assert.ok(antigravity.frames.every(frame => frame.payload.message === answer));
  assert.equal(antigravity.link.waitFrame.payload.followups[0], 'inspect');
  antigravity.link.onFrame({type:'resolveChecked', payload:antigravity.payload});
  assert.equal((await changed).structuredContent.text, 'original follow-up');
  assert.equal((await antigravity.call({...retry, renewalId:next.renewalId})).isError, true);
  assert.equal(antigravity.linkCount(), 0);
  console.log('PASS: Antigravity keep-alive reuses the original long answer and rejects stale or mismatched renewal IDs.');
  console.log('PASS: legacy failure reproduced; attached receipt, 45s detached rejection, late renewal, images and one-time delivery.');
})().catch(error => {console.error(error); process.exitCode = 1;});
