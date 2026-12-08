// Exercise sending through Linger with a private SDK reader and desktop app-server fixture.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { setTimeout: wait } = require('node:timers/promises');
const { serveRenderer } = require('./fixtures/chatgpt-stop-renderer.cjs');

const binary = path.resolve(process.argv[2]);
const sdk = `
const fs = require('node:fs');
const thread = JSON.parse(fs.readFileSync('thread.json'));
fs.appendFileSync('sdk-pids', process.pid + '\\n');
if (fs.existsSync('finish-fixture')) process.exit(0);
fs.watchFile('finish-fixture', { interval: 100 }, stat => {
  if (stat.nlink) process.exit(0);
});
require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
  const { id, method, params } = JSON.parse(line);
  if (id === undefined) return;
  fs.appendFileSync('sdk.log', method + '\\n');
  let result = {};
  let error;
  if (method === 'account/read') result = { account: { type: 'chatgpt' }, userId: 'fixture-user' };
  if (method === 'thread/read') result = { thread };
  if (method === 'thread/resume') error = { code: -32000, message: 'thread ' + params.threadId + ' already has an active writer' };
  if (method === 'thread/turns/list') result = { data: [{ id: 'previous', status: 'interrupted' }] };
  process.stdout.write(JSON.stringify({ id, result, error }) + '\\n');
});
`;

async function eventually(probe, description) {
  const deadline = Date.now() + 16000;
  while (Date.now() < deadline) {
    const value = await probe();
    if (value) return value;
    await wait(70);
  }
  throw Error(description);
}

async function check(mode) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lg-writer-')));
  const profile = path.join(root, 'profile');
  fs.mkdirSync(profile);
  const thread = { id: randomUUID(), cwd: root, path: path.join(root, 'rollout.jsonl'),
    modelProvider: 'openai', status: { type: mode === 'busy' ? 'active' : 'idle' } };
  fs.writeFileSync(thread.path, '');
  fs.writeFileSync(path.join(root, 'thread.json'), JSON.stringify(thread));
  fs.writeFileSync(path.join(root, 'app-server'), sdk);
  const sid = 'chatgpt-desktop-writer-fixture';
  const settings = { model: 'fixture-model', reasoningEffort: 'high', serviceTier: null,
    sandbox: { type: 'dangerFullAccess' }, approvalPolicy: 'never' };
  const row = { id: sid, title: 'Desktop writer fixture', platform: 'chatgpt', workspace: root,
    workspace_source: 'authoritative', chatgptTransport: 'silent', chatgptThreadId: thread.id, pageThreadId: thread.id,
    chatgptNativeRolloutPath: thread.path, preferredModel: settings.model, preferredEffort: 'low',
    chatgptPendingModelOptions: mode !== 'busy', messages: [{ id: 'previous', role: 'assistant', ts: 1, body: 'Original reply' }] };
  if (mode === 'refused') row.chatgptNativeReceipt = { status: 'accepted', turnId: 'previous', clientUserMessageId: 'previous-client' };
  const write = (name, value) => fs.writeFileSync(path.join(profile, name), JSON.stringify(value));
  const token = randomUUID();
  write('control.json', { token });
  write('sessions.json', { sessions: [row], activeSessionId: sid });
  const endpoint = process.platform === 'win32' ? '\\\\.\\pipe\\linger-shared-owner-test-' + thread.id
    : path.join(os.tmpdir(), 'lg-shared-' + thread.id.slice(0, 8) + '.sock');
  const requests = [];
  const turns = [];
  const listeners = new Set();
  let submission, child, renderer, ready;
  function finish() {
    const { clientUserMessageId } = submission;
    const turn = { id: randomUUID(), status: 'completed', items: [
      { type: 'userMessage', id: 'user-item', clientId: clientUserMessageId },
      { type: 'agentMessage', id: 'answer', phase: 'final_answer', text: 'Recovered reply' },
    ]};
    submission = null;
    turns.unshift(turn);
    return turn;
  }
  const window = {
    addEventListener: (_, listener) => listeners.add(listener),
    removeEventListener: (_, listener) => listeners.delete(listener),
    electronBridge: { async sendMessageFromView({ type, hostId, request }) {
      const { method, params, id } = request;
      requests.push(method);
      assert.equal(type, 'mcp-request');
      assert.equal(hostId, 'local');
      if (method !== 'account/read') assert.equal(params.threadId, thread.id);
      const message = { id, result: {} };
      switch (method) {
        case 'account/read':
          message.result = { account: { type: 'chatgpt' }, userId: 'fixture-user' };
          break;
        case 'thread/read':
          message.result = { thread: mode === 'wrong-thread' ? { ...thread, id: randomUUID() } : thread };
          break;
        case 'thread/resume': message.result = { ...settings, thread }; break;
        case 'thread/settings/update':
          settings.reasoningEffort = params.effort;
          break;
        case 'thread/turns/list': message.result = { data: turns }; break;
        case 'thread/queue/list': message.result = { data: submission ? [submission] : [] }; break;
        case 'thread/queue/add': {
          assert.equal(submission, undefined);
          assert.equal(settings.reasoningEffort, 'low');
          assert.equal(params.input[0].text, 'Fixture question');
          assert.equal(params.input[1].type, 'image');
          submission = { id: 'queued-exact', clientUserMessageId: params.clientUserMessageId };
          message.result = { queuedSubmission: submission };
          if (mode === 'phone') finish();
          if (mode === 'missing-ack') return;
          break;
        }
        case 'thread/queue/start':
          assert.equal(params.queuedSubmissionId, 'queued-exact');
          if (submission) message.result = { turn: finish() };
          else message.error = { code: -32000, message: 'Already started by the owner' };
          break;
        default: assert.fail('Unexpected request: ' + method);
      }
      const data = { type: 'mcp-response', hostId, message };
      for (const listener of [...listeners]) listener({ source: window, origin: 'app://-', data });
    } },
  };
  const env = { ...process.env };
  for (const key of Object.keys(env)) if (/^(CODEX_|_CODEX_|OPENAI_|CHATGPT_|MCP_)/.test(key)) delete env[key];
  const api = async (route, body) => {
    const response = await fetch('http://127.0.0.1:' + ready.port + route, {
      headers: { Authorization: 'Bearer ' + ready.token, 'Content-Type': 'application/json' },
      method: 'POST', body: JSON.stringify(body), signal: AbortSignal.timeout(28000),
    });
    return { status: response.status, value: await response.json() };
  };
  try {
    if (mode === 'refused' && process.platform !== 'win32') {
      const original = path.join(root, 'socket');
      const server = net.createServer();
      server.listen(original);
      await once(server, 'listening');
      try { fs.linkSync(original, endpoint); }
      finally { await new Promise(resolve => server.close(resolve)); }
    }
    renderer = await serveRenderer(window);
    child = spawn(binary, ['--workflow-host', profile], {
      env: { ...env, CODEX_HOME: root, LINGER_TEST_RESUME_TOKEN: token, LINGER_TEST_NATIVE_EXECUTABLE: process.execPath,
        LINGER_TEST_SHARED_OWNER_PIPE: endpoint, LINGER_CHATGPT_CDP_PORT: String(renderer.port),
        LINGER_CHATGPT_NO_RELAUNCH: '1', LINGER_LICENSE_SKIP: '1' },
      windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
    });
    let errors = '';
    child.stderr.on('data', data => { errors += data; });
    const stored = () => JSON.parse(fs.readFileSync(path.join(profile, 'sessions.json'))).sessions[0];
    ready = await eventually(() => {
      if (child.exitCode !== null) throw Error(errors);
      const control = JSON.parse(fs.readFileSync(path.join(profile, 'control.json')));
      return control.pid === child.pid && control;
    }, 'Private host did not start');
    const input = { sessionId: sid, text: 'Fixture question', images: [{
      name: 'fixture.png', mimeType: 'image/png', data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNQ1vP7DwACtgGfKFBargAAAABJRU5ErkJggg==',
    }] };
    const desktopSend = () => api('/chatgpt', { op: 'send', ...input, deliveryId: 'exact-delivery' });
    let sent;
    if (mode === 'phone') {
      const phone = async (suffix, body) => {
        const response = await fetch('http://127.0.0.1:' + ready.mobilePort + '/api/' + suffix, {
          method: body ? 'POST' : 'GET', headers: { 'Content-Type': 'application/json' },
          body: body && JSON.stringify(body), signal: AbortSignal.timeout(28000),
        });
        return response.json();
      };
      const key = 'k=' + encodeURIComponent(ready.token);
      const value = await phone('reply?' + key, { ...input, requestId: 'exact-delivery', queue: false });
      const accepted = value.pending ? await eventually(async () => {
        const status = await phone('reply-status?' + key + '&sessionId=' + sid + '&requestId=exact-delivery');
        return !status.pending && status;
      }, 'Phone receipt not confirmed') : value;
      sent = accepted.sent === true || accepted.accepted === true;
      assert.ok(sent, JSON.stringify({ accepted, requests, errors }));
    } else {
      const { status, value } = await desktopSend();
      sent = status === 200 && value === true;
      const diagnostic = JSON.stringify({ status, value, requests, errors });
      if (mode === 'busy') {
        assert.equal(status, 200, diagnostic);
        assert.equal(value, false, diagnostic);
        assert.ok(requests.includes('thread/read'), diagnostic);
      } else if (mode === 'wrong-thread') {
        assert.equal(status, 409, diagnostic);
        assert.match(value.error, /ChatGPT 桌面未确认原线程/, diagnostic);
      } else {
        assert.ok(sent, diagnostic);
      }
    }
    if (['busy', 'wrong-thread'].includes(mode)) {
      assert.equal(sent, false);
      assert.equal(turns.length, 0);
    } else {
      assert.equal(sent, true);
      await eventually(() => stored().chatgptNativeReceipt?.status === 'completed', 'Owner reply did not settle');
      assert.deepEqual(stored().messages.map(message => message.role), ['assistant', 'user', 'assistant']);
      assert.equal(stored().messages.at(-1).body, 'Recovered reply');
      assert.deepEqual(await desktopSend(), { status: 200, value: true });
      assert.equal(turns.length, 1);
    }
    assert.equal(stored().chatgptThreadId, thread.id);
    assert.equal(stored().chatgptTransport, 'silent');
    assert.equal(stored().messages[0].body, 'Original reply');
    assert.equal(requests.filter(method => method === 'thread/queue/add').length, sent ? 1 : 0);
    assert.ok(!fs.readFileSync(path.join(root, 'sdk.log'), 'utf8').includes('turn/start'));
    console.log('PASS desktop owner ' + mode);
  } finally {
    fs.writeFileSync(path.join(root, 'finish-fixture'), '');
    try {
      if (child && child.exitCode === null && child.signalCode === null) {
        try {
          if (ready) await api('/shutdown', {});
        } finally {
          if (child.exitCode === null && child.signalCode === null) {
            const exited = once(child, 'exit');
            child.kill();
            await exited;
          }
        }
      }
    } finally {
      if (renderer) await renderer.close();
      const pidFile = path.join(root, 'sdk-pids');
      if (fs.existsSync(pidFile)) {
        const owned = fs.readFileSync(pidFile, 'utf8').trim().split('\n').map(Number).filter(Boolean);
        await eventually(() => owned.every(pid => {
          try {
            process.kill(pid, 0);
            return false;
          } catch (error) {
            if (error.code !== 'ESRCH') throw error;
            return true;
          }
        }), 'Fixture SDK process did not exit');
      }
      if (process.platform !== 'win32' && fs.existsSync(endpoint)) fs.unlinkSync(endpoint);
      fs.rmSync(root, { recursive: true, force: true });
    }
  }
}

(async () => {
  const modes = process.argv[3] ? [process.argv[3]] : ['refused', 'phone', 'missing-ack', 'busy', 'wrong-thread'];
  for (const mode of modes) await check(mode);
})().catch(error => { console.error(error); process.exitCode = 1; });
