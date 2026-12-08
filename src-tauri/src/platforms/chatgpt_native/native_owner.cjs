'use strict';
// Keep the SDK's initialized stdio connection (and its private MCP process)
// across a desktop replacement. One authenticated controller per session.
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const crypto = require('node:crypto');
const { spawn } = require('node:child_process');
const FRAME_LIMIT = 128 * 1024 * 1024;

function lines(stream, limit, onLine, invalid) {
  let parts = [], bytes = 0;
  stream.on('data', chunk => {
    let start = 0;
    while (start < chunk.length) {
      const end = chunk.indexOf(10, start);
      const part = chunk.subarray(start, end < 0 ? chunk.length : end);
      bytes += part.length;
      if (bytes + 1 > limit()) { stream.pause(); invalid(); return; }
      if (part.length) parts.push(part);
      if (end < 0) return;
      const line = Buffer.concat(parts, bytes).toString('utf8');
      parts = []; bytes = 0;
      onLine(line);
      start = end + 1;
    }
  });
}

function serve(config) {
  const env = { ...process.env };
  // Windows treats environment names case-insensitively. Drop inherited variants
  // so the independently launched SDK receives exactly the controller's profile.
  for (const [key, value] of Object.entries(config.env)) {
    for (const inherited of Object.keys(env)) {
      if (inherited.toUpperCase() === key.toUpperCase()) delete env[inherited];
    }
    env[key] = value;
  }
  for (const key of Object.keys(env)) {
    const upper = key.toUpperCase();
    if ((/^(CODEX_|CHATGPT_|OPENAI_)/.test(upper) && upper !== 'CODEX_HOME') ||
        upper === 'INTERNAL_ORIGINATOR_OVERRIDE' || config.remove.includes(upper)) delete env[key];
  }
  const engine = spawn(config.engine, config.args, {
    cwd: config.cwd, env, windowsHide: true, stdio: ['pipe', 'pipe', 'ignore']
  });
  const ownerFile = path.join(config.dir, 'owner.json');
  const requests = new Map(), pending = new Map(), runningTurns = new Set();
  const bindingMethods = new Set(['thread/start', 'thread/resume', 'thread/fork']);
  let client = null, epoch = 0, sequence = 0, initialized = false, initResult, binding = null;
  let lastAnswer, lastTerminal;
  let grace, exitTimer, closing = false, published = false;
  const sockets = new Set();
  // A tool can inherit the SDK's stdout and keep its 'close' event pending
  // after the SDK exits. Release the guardian's job even in that case.
  const boundExit = () => { exitTimer ??= setTimeout(() => process.exit(0), 1500).unref(); };
  const stop = () => { if (!closing) { closing = true; boundExit(); engine.kill(); } };
  function scheduleIdleCleanup() {
    clearTimeout(grace);
    if (client || closing || runningTurns.size) return;
    for (const request of requests.values()) {
      if (request.start && !request.start.observed) return;
    }
    grace = setTimeout(stop, epoch ? config.graceMs : 20000);
  }
  const proof = (role, nonce) => crypto.createHmac('sha256', config.secret).update(role + ':' + nonce).digest('hex');
  function write(socket, value) { return socket.write(JSON.stringify(value) + '\n'); }
  function forward(line) {
    const socket = client;
    if (socket && !socket.destroyed && !socket.write(line + '\n')) {
      engine.stdout.pause(); socket.once('drain', () => engine.stdout.resume());
    }
  }
  lines(engine.stdout, () => FRAME_LIMIT, line => {
    let frame;
    try { frame = JSON.parse(line); } catch { forward(line); return; }
    if (frame.id != null && frame.method) {
      // Deliver unanswered server requests only after the new actor knows the
      // turn it owns. A recovery never manufactures an approval or a reply.
      pending.set(frame.id, frame);
      if (pending.size > 256) { stop(); return; }
      if (client?.receivesRequests) forward(line);
      return;
    }
    if (frame.id != null) {
      const request = requests.get(frame.id);
      requests.delete(frame.id);
      if (!request) return;
      // Even a response to a disconnected controller confirms whether this
      // owner still has work. A terminal notification can precede the ACK.
      if (request.start) {
        const turn = frame.result?.turn;
        if (turn?.id) {
          if (['completed', 'failed', 'interrupted'].includes(turn.status)) runningTurns.delete(turn.id);
          else if (!request.start.completed.has(turn.id)) runningTurns.add(turn.id);
        }
        scheduleIdleCleanup();
      }
      if (request.method === 'initialize' && frame.result) initResult = frame.result;
      if (frame.result?.thread?.id && bindingMethods.has(request.method)) {
        const { turns, ...thread } = frame.result.thread;
        if (request.method !== 'thread/fork') binding = { ...frame.result, thread };
        else if (request.fork && thread.forkedFromId === request.fork.threadId && thread.id !== request.fork.threadId) {
          binding = { ...frame.result, thread, lingerQuotaFork: request.fork };
        }
      }
      if (request.epoch !== epoch) return;
    }
    if (frame.method === 'turn/started' && frame.params?.turn?.id) {
      lastAnswer = null; lastTerminal = null;
      const { threadId, turn } = frame.params;
      runningTurns.add(turn.id);
      for (const request of requests.values()) {
        if (request.start && request.start.threadId === threadId && !request.start.observed) {
          request.start.observed = turn.id;
          break;
        }
      }
      scheduleIdleCleanup();
    }
    if (frame.method === 'item/completed' && frame.params?.item?.type === 'agentMessage') lastAnswer = frame;
    if (frame.method === 'turn/completed') {
      const { threadId, turn } = frame.params;
      lastTerminal = { method: frame.method, params: { threadId, turn: { id: turn.id, status: turn.status, error: turn.error } } };
      runningTurns.delete(turn.id);
      for (const request of requests.values()) {
        if (request.start && request.start.threadId === threadId) request.start.completed.add(turn.id);
      }
      scheduleIdleCleanup();
      for (const [id, request] of pending) {
        if (request.params?.threadId === threadId && request.params?.turnId === turn.id) pending.delete(id);
      }
    }
    if (frame.method === 'thread/settings/updated' && binding && frame.params?.threadId === binding.thread.id) {
      const settings = frame.params.threadSettings || {};
      for (const [to, from] of [['model','model'], ['reasoningEffort','effort'], ['serviceTier','serviceTier']]) {
        if (Object.hasOwn(settings, from)) binding[to] = settings[from];
      }
    }
    if (frame.id != null || client?.receivesRequests) forward(line);
  }, stop);
  engine.stdin.on('error', stop);
  const server = net.createServer(socket => {
    if (sockets.size >= 12) { socket.destroy(); return; }
    sockets.add(socket);
    socket.setNoDelay(true);
    socket.setTimeout(4000, () => socket.destroy());
    let nonce = null, authenticated = false;
    socket.on('error', () => socket.destroy());
    socket.on('close', () => {
      sockets.delete(socket);
      if (client === socket) { client = null; engine.stdout.resume(); scheduleIdleCleanup(); }
    });
    lines(socket, () => authenticated ? FRAME_LIMIT : 1024, line => {
      let frame;
      try { frame = JSON.parse(line); } catch { socket.destroy(); return; }
      if (!authenticated) {
        if (!nonce && typeof frame.hello === 'string' && /^[\w-]{24,128}$/.test(frame.hello)) {
          nonce = crypto.randomBytes(32).toString('hex');
          write(socket, { proof: proof('host', frame.hello), nonce }); return;
        }
        if (!nonce || typeof frame.auth !== 'string' || !/^[a-f0-9]{64}$/.test(frame.auth) ||
            !crypto.timingSafeEqual(Buffer.from(frame.auth, 'hex'), Buffer.from(proof('client', nonce), 'hex'))) {
          socket.destroy(); return;
        }
        const bindingInFlight = [...requests.values()].some(r => r.method === 'initialize' || bindingMethods.has(r.method));
        if (client || closing || bindingInFlight) { socket.end('{"busy":true}\n'); return; }
        authenticated = true; client = socket; epoch++; clearTimeout(grace);
        socket.setTimeout(0);
        socket.receivesRequests = !binding;
        write(socket, { session: config.session, generation: config.generation, sequence, initialized, binding });
        return;
      }
      if (client !== socket) return;
      if (frame.id != null && frame.method) {
        sequence = Math.max(sequence, Number(frame.id) || 0);
        if (frame.method === 'linger/ownerPending') {
          socket.receivesRequests = true;
          // Separate frames retain the SDK's individual message size bound.
          write(socket, { id: frame.id, result: {} });
          if (lastAnswer) write(socket, lastAnswer);
          if (lastTerminal) write(socket, lastTerminal);
          for (const request of pending.values()) write(socket, request);
          return;
        }
        if (frame.method === 'initialize' && initResult) { write(socket, { id: frame.id, result: initResult }); return; }
        const { threadId, lastTurnId, deferGoalContinuation } = frame.params || {};
        const fork = frame.method === 'thread/fork' && deferGoalContinuation === true &&
          typeof threadId === 'string' && typeof lastTurnId === 'string' ? { threadId, lastTurnId } : undefined;
        const start = frame.method === 'turn/start' ? { threadId, observed: null, completed: new Set() } : undefined;
        requests.set(frame.id, { epoch, method: frame.method, fork, start });
      } else if (frame.id != null) {
        if (!pending.delete(frame.id)) return;
      } else if (frame.method === 'initialized') initialized = true;
      if (!engine.stdin.write(line + '\n')) {
        socket.pause(); engine.stdin.once('drain', () => socket.resume());
      }
    }, () => socket.destroy());
  });
  server.on('error', stop);
  engine.once('spawn', () => server.listen(0, '127.0.0.1', () => {
    const descriptor = { version: 1, session: config.session, generation: config.generation,
      cwd: config.cwd, clientAccountBinding: config.clientAccountBinding, port: server.address().port,
      secret: config.secret, jobName: config.jobName };
    const tmp = ownerFile + '.' + config.generation;
    fs.writeFileSync(tmp, JSON.stringify(descriptor), { flag: 'wx', mode: 0o600 });
    fs.renameSync(tmp, ownerFile);
    published = true; scheduleIdleCleanup();
  }));
  engine.once('error', error => fs.writeFileSync(config.errorFile, error.message));
  engine.once('exit', boundExit);
  engine.once('close', () => {
    closing = true; clearTimeout(grace);
    if (published) { try { fs.unlinkSync(ownerFile); } catch {} }
    server.close();
    for (const socket of sockets) socket.end();
    setTimeout(() => process.exit(0), 250).unref();
  });
}

let input = '';
process.stdin.setEncoding('utf8').on('data', chunk => { input += chunk; });
process.stdin.on('end', () => serve(JSON.parse(input)));
