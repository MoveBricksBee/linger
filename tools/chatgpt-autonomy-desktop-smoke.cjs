// Private renderer and JSONL adapter only. No installed desktop or real thread.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createHash, randomUUID } = require('node:crypto');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { createInterface } = require('node:readline');
const { serveRenderer } = require('./fixtures/chatgpt-stop-renderer.cjs');

async function check() {
  const root = path.resolve(__dirname, '../src-tauri/src/platforms');
  const thread = { id: randomUUID(), cwd: root, path: __filename, modelProvider: 'openai', status: { type: 'idle' } };
  const settings = { model: 'fixture', reasoningEffort: 'high', serviceTier: 'default',
    sandbox: { type: 'dangerFullAccess' }, activePermissionProfile: { id: ':danger-full-access', extends: null },
    approvalPolicy: 'never' };
  const requests = [];
  let userId = 'fixture-user';
  const renderer = await serveRenderer({
    addEventListener() {}, removeEventListener() {},
    electronBridge: { sendMessageFromView({ request: { id, method, params } }) {
      requests.push(method);
      if (!method.startsWith('account/')) assert.equal(params.threadId, thread.id);
      let result;
      switch (method) {
        case 'account/read': result = { account: { type: 'chatgpt' }, userId }; break;
        case 'account/rateLimits/read': result = { accountId: 'workspace' }; break;
        case 'thread/read': result = { thread }; break;
        case 'thread/resume':
          assert.deepEqual(JSON.parse(JSON.stringify(params)), { threadId: thread.id, excludeTurns: true });
          if (thread.status.type === 'notLoaded') thread.status.type = 'idle';
          result = { thread, ...settings }; break;
        case 'thread/queue/list': result = { data: [] }; break;
        case 'thread/queue/add': result = { queuedSubmission: { id: 'q', clientUserMessageId: params.clientUserMessageId } }; break;
        case 'thread/queue/start': result = { turn: { id: 'accepted' } }; break;
        case 'thread/turns/list': result = { data: [{ id: 'accepted', status: 'inProgress' }] }; break;
        default: throw Error(method);
      }
      return { type: 'mcp-response', hostId: 'local', message: { id, result } };
    } },
  });
  async function connection(run) {
    const child = spawn(process.execPath, [path.join(root, 'chatgpt_native/desktop_owner.cjs'),
      'ws://127.0.0.1:' + renderer.port + '/main', fs.readFileSync(path.join(root, 'chatgpt_lifecycle_ui.js'), 'utf8')],
    { windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] });
    const exit = once(child, 'exit');
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const deadline = setTimeout(() => child.kill(), 12000);
    let id = 0;
    try {
      await run(async (method, params = {}) => {
        child.stdin.write(JSON.stringify({ id: ++id, method, params: { threadId: thread.id, ...params } }) + '\n');
        for (;;) {
          const frame = JSON.parse((await lines.next()).value);
          if (frame.id === id) return frame;
        }
      });
    } finally {
      clearTimeout(deadline);
      if (child.exitCode == null && child.signalCode == null) child.kill();
      await exit;
    }
  }
  try {
    const attach = { cwd: root, rolloutPath: thread.path };
    await connection(async call => {
      const { result } = await call('linger/attach', { ...attach, readOnly: true });
      assert.equal(result.cwd, fs.realpathSync(root));
      assert.equal(result.threadSettings.model, settings.model);
      assert.deepEqual(requests.sort(), ['account/read', 'thread/read', 'thread/resume']);
    });
    thread.status.type = 'notLoaded';
    const digest = text => createHash('sha256').update(text).digest('hex');
    const resumeOwner = { userDigest:digest(userId), workspaceDigest:digest('workspace') };
    await connection(async call => {
      assert.ok((await call('linger/attach', { ...attach, readOnly:true })).error);
    });
    await connection(async call => {
      assert.match((await call('linger/attach', { ...attach, readOnly:true,
        resumeOwner:{ ...resumeOwner, workspaceDigest:digest('other') } })).error.message, /其他账号/);
    });
    assert.equal(thread.status.type, 'notLoaded');
    await connection(async call => {
      const response = await call('linger/attach', { ...attach, readOnly:true, resumeOwner });
      assert.equal(response.result.threadId, thread.id);
      assert.equal(thread.status.type, 'idle');
      assert.ok(!requests.includes('thread/queue/add'));
    });
    await connection(async call => {
      const expectedModel = { model: settings.model, effort: 'high', serviceTier: 'standard' };
      const expectedPermissions = { sandbox: settings.sandbox, approvalPolicy: 'never',
        activePermissionProfile: settings.activePermissionProfile };
      const account = { userDigest: createHash('sha256').update(userId).digest('hex') };
      assert.ok((await call('linger/attach', { ...attach, expectedModel, expectedPermissions, account })).result);
      const probe = (await call('linger/probe')).result;
      assert.deepEqual(probe.modelOptions, expectedModel);
      assert.deepEqual(probe.permissions, expectedPermissions);
      const send = () => call('turn/start', { clientUserMessageId: 'client', input: [] });
      settings.approvalPolicy = 'on-request';
      assert.match((await send()).error.message, /权限已变化/);
      settings.approvalPolicy = 'never';
      settings.serviceTier = 'priority';
      assert.match((await send()).error.message, /付费选项已变化/);
      settings.serviceTier = 'default';
      userId = 'other';
      assert.match((await send()).error.message, /其他账号/);
      userId = 'fixture-user';
      assert.ok((await call('thread/settings/update')).error);
      assert.ok(!requests.includes('thread/settings/update') && !requests.includes('thread/queue/add'));
      assert.equal((await send()).result.turn.id, 'accepted');
      thread.status.type = 'active';
      assert.equal((await call('linger/probe')).result.turnId, 'accepted');
      assert.equal(requests.filter(method => method === 'thread/queue/add').length, 1);
    });
  } finally { await renderer.close(); }
}
check().then(() => console.log('PASS desktop autonomy inspection and dispatch guards'));
