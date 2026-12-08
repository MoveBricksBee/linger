'use strict';
// Drive the native broker's normal JSON frames with in-memory streams and a
// virtual clock. A disconnected fixture owns no OS processes or listening ports.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const path = require('node:path');
const { PassThrough } = require('node:stream');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_native/native_owner.cjs'), 'utf8');
const graceMs = 100;
const config = { env: {}, remove: [], dir: '.', secret: 'fixture', session: 'session', generation: 'one', graceMs };
const threadId = 'thread';
const turn = { id: 'turn', status: 'inProgress' };
const start = { method: 'turn/start', id: 1, params: { threadId } };
const ack = { id: 1, result: { turn } };
const started = { method: 'turn/started', params: { threadId, turn } };
const terminal = status => ({ method: 'turn/completed', params: { threadId, turn: { ...turn, status } } });

function fixture() {
  let now = 0, accept;
  const timers = new Map();
  const engine = new EventEmitter();
  engine.stdin = new PassThrough();
  engine.stdout = new PassThrough();
  engine.killed = false;
  engine.kill = () => { engine.killed = true; };
  function later(callback, ms) {
    const timer = { unref() { return this; } };
    timers.set(timer, { at: now + ms, callback });
    return timer;
  }
  const server = new EventEmitter();
  server.listen = (_port, _host, ready) => ready();
  server.address = () => ({ port: 9999 });
  const stdin = new PassThrough();
  vm.runInNewContext(source, {
    require(name) {
      if (name === 'node:child_process') return { spawn: () => engine };
      if (name === 'node:fs') return { writeFileSync() {}, renameSync() {} };
      if (name === 'node:net') return { createServer(callback) { accept = callback; return server; } };
      return require(name);
    },
    process: { stdin, env: {}, exit() {} }, Buffer,
    setTimeout: later, clearTimeout: timer => timers.delete(timer),
  });
  stdin.write(JSON.stringify(config));
  stdin.emit('end');
  engine.emit('spawn');
  return {
    engine,
    event(frame) { engine.stdout.write(JSON.stringify(frame) + '\n'); },
    advance(ms) {
      const until = now + ms;
      for (;;) {
        const next = [...timers].filter(([, t]) => t.at <= until).sort((a, b) => a[1].at - b[1].at)[0];
        if (!next) break;
        timers.delete(next[0]);
        now = next[1].at;
        next[1].callback();
      }
      now = until;
    },
    connect() {
      const socket = new EventEmitter(), frames = [];
      socket.setNoDelay = socket.setTimeout = () => {};
      socket.write = line => { frames.push(JSON.parse(line)); return true; };
      const send = frame => socket.emit('data', Buffer.from(JSON.stringify(frame) + '\n'));
      accept(socket);
      send({ hello: 'a'.repeat(32) });
      const auth = crypto.createHmac('sha256', config.secret).update('client:' + frames[0].nonce).digest('hex');
      send({ auth });
      assert.equal(frames.pop().session, config.session);
      return { send, frames, close: () => socket.emit('close') };
    },
  };
}

{
  const f = fixture(), old = f.connect();
  old.send(start);
  old.close();
  f.advance(graceMs * 2);
  assert.equal(f.engine.killed, false, 'an in-flight submission survives disconnect before SDK acceptance');
  f.connect().close(); // Change controller generation before the old ACK arrives.
  f.event(ack);
  f.advance(graceMs * 2);
  assert.equal(f.engine.killed, false, 'an old controller ACK still identifies a running turn without a started event');
  const control = f.connect();
  const interrupt = { id: 2, method: 'turn/interrupt', params: { threadId, turnId: turn.id } };
  control.send(interrupt);
  assert.deepEqual(f.engine.stdin.read().toString().trim().split('\n').map(JSON.parse), [start, interrupt]);
  f.event(terminal('interrupted'));
  assert.equal(control.frames.at(-1).params.turn.status, 'interrupted');
  control.close();
  f.advance(graceMs + 1);
  assert.equal(f.engine.killed, true, 'explicit stop leaves an idle owner eligible for cleanup');
}

{
  const f = fixture(), old = f.connect();
  old.send(start);
  f.event(started);
  old.close();
  const approval = { method: 'item/commandExecution/requestApproval', id: 90, params: { threadId, turnId: turn.id } };
  f.event(approval);
  f.advance(graceMs * 10);
  assert.equal(f.engine.killed, false, 'pending approval keeps its SDK alive');
  const control = f.connect();
  control.send({ id: 2, method: 'linger/ownerPending' });
  assert.deepEqual(control.frames.at(-1), approval);
  control.close();
  f.event(terminal('completed'));
  f.event(ack); // A delayed accepted ACK must not revive the completed turn.
  f.advance(graceMs + 1);
  assert.equal(f.engine.killed, true, 'completion while disconnected starts idle cleanup');
}

{
  const f = fixture(), controller = f.connect();
  controller.send(start);
  controller.close();
  f.event({ id: 1, error: { message: 'start rejected' } });
  f.advance(graceMs + 1);
  assert.equal(f.engine.killed, true, 'a rejected submission allows cleanup');
}
{
  const f = fixture(), controller = f.connect();
  controller.send(start);
  controller.close();
  f.event(started);
  f.event(terminal('failed'));
  f.advance(graceMs + 1);
  assert.equal(f.engine.killed, true, 'a started turn with a known terminal outcome can be reaped even if the ACK never arrives');
}
console.log('PASS native owner survives offline starts, running turns and approvals, and reaps settled sessions');
