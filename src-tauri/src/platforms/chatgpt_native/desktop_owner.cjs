// JSONL adapter to the already loaded thread on the desktop's local app server.
'use strict';
const { createHash } = require('node:crypto');
const { realpathSync } = require('node:fs');
const { isDeepStrictEqual } = require('node:util');
const readline = require('node:readline');

const endpoint = new URL(process.argv.at(-2));
const lifecycle = process.argv.at(-1);
if (endpoint.protocol !== 'ws:' || !['127.0.0.1', '[::1]', 'localhost'].includes(endpoint.hostname)
    || endpoint.username || endpoint.password) {
  throw Error('ChatGPT 桌面连接不是本机端点');
}

// Applied in the renderer before returning history to the adapter.
function selectTurn(response, receipt) {
  if (!Array.isArray(response.result?.data)) return response;
  const client = receipt.clientUserMessageId;
  const turn = client && response.result.data.find(turn =>
    (!receipt.turnId || receipt.turnId === turn.id)
    && turn.items?.some(item => item.type === 'userMessage'
      && [item.clientId, item.clientUserMessageId, item.id].includes(client)));
  const fields = {
    userMessage: ['id', 'clientId', 'clientUserMessageId'],
    agentMessage: ['id', 'phase', 'text'],
    mcpToolCall: ['id', 'server', 'tool', 'arguments', 'result', 'status'],
    fileChange: ['id', 'status', 'changes'],
  };
  const items = (turn?.items || []).flatMap(item => {
    if (!Object.hasOwn(fields, item.type)
        || item.type === 'mcpToolCall' && (item.server !== 'linger' || !item.tool?.endsWith('wait_for_user_input'))) return [];
    return [Object.fromEntries(['type', ...fields[item.type]].map(key => [key, item[key]]))];
  });
  return { result: {
    turn: turn ? { id: turn.id, status: turn.status, error: turn.error, items } : null,
    nextCursor: response.result.nextCursor,
  }};
}

const socket = new WebSocket(endpoint);
const pending = new Map();
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
let sequence = 0;
let threadId, cwd, rolloutPath, account, timer;
let polling = false;
let expectedPermissions, expectedModel;
const connected = new Promise((resolve, reject) => {
  const deadline = setTimeout(() => reject(Error('连接 ChatGPT 桌面客户端超时')), 3500);
  socket.addEventListener('open', () => { clearTimeout(deadline); resolve(); }, { once: true });
  socket.addEventListener('error', () => { clearTimeout(deadline); reject(Error('连接 ChatGPT 桌面客户端失败')); }, { once: true });
});
connected.catch(() => {});
socket.addEventListener('message', event => {
  const message = JSON.parse(event.data);
  pending.get(message.id)?.(message.result?.result?.value);
});
function disconnect() {
  clearInterval(timer);
  for (const complete of pending.values()) complete();
  socket.close();
}
socket.addEventListener('close', () => {
  disconnect();
  lines.close();
  process.stdin.pause();
});

async function request(method, params = {}, receipt) {
  await connected;
  const evaluate = `(${lifecycle})(${JSON.stringify({ appServer: { method, params } })})`;
  const expression = receipt
    ? `(async () => (${selectTurn})(await ${evaluate}, ${JSON.stringify(receipt)}))()`
    : evaluate;
  const response = await new Promise((resolve, reject) => {
    if (socket.readyState !== WebSocket.OPEN) return reject(Error('ChatGPT 桌面连接已关闭'));
    const id = ++sequence;
    const complete = value => { clearTimeout(deadline); pending.delete(id); resolve(value); };
    const deadline = setTimeout(() => complete(), 3500);
    pending.set(id, complete);
    socket.send(JSON.stringify({ id, method: 'Runtime.evaluate', params: {
      expression, awaitPromise: true, returnByValue: true,
    }}));
  });
  if (response?.error) {
    const error = Error(response.error.message || 'ChatGPT 桌面请求失败');
    error.code = response.error.code;
    throw error;
  }
  if (!response?.result) throw Error('ChatGPT 桌面尚未确认请求');
  return response.result;
}

function verifyThread(thread, allowUnloaded = false) {
  if (thread?.id !== threadId || thread.modelProvider !== 'openai' || !thread.cwd || !thread.path
      || realpathSync(thread.cwd) !== cwd || rolloutPath && realpathSync(thread.path) !== rolloutPath
      || !(['idle', 'active'].includes(thread.status?.type) || allowUnloaded && thread.status?.type === 'notLoaded')) {
    throw Error('ChatGPT 桌面未确认原线程、项目目录或写入状态');
  }
  return thread;
}

async function readThread(allowUnloaded = false) {
  return verifyThread((await request('thread/read', { threadId, includeTurns: false })).thread, allowUnloaded);
}

async function verifyAccount(expected = account) {
  const login = await request('account/read', { refreshToken: false });
  const digest = id => typeof id === 'string' && id && createHash('sha256').update(id).digest('hex');
  const user = digest(login.userId);
  let workspace = digest(login.workspaceRouting?.chatgptAccountId);
  if (login.account?.type === 'chatgpt' && expected?.workspaceDigest && !workspace && user === expected.userDigest) {
    workspace = digest((await request('account/rateLimits/read')).accountId);
    const after = await request('account/read', { refreshToken: false });
    if (after.userId !== login.userId || !isDeepStrictEqual(after.account, login.account)) {
      throw Error('ChatGPT 桌面账号已变化，未发送');
    }
  }
  if (login.account?.type !== 'chatgpt' || expected
      && (user !== expected.userDigest || expected.workspaceDigest && workspace !== expected.workspaceDigest)) {
    throw Error('ChatGPT 桌面使用了其他账号，未发送');
  }
}

function settings(response) {
  return { model: response.model, effort: response.reasoningEffort, serviceTier: response.serviceTier,
    activePermissionProfile: response.activePermissionProfile, sandboxPolicy: response.sandbox,
    approvalPolicy: response.approvalPolicy };
}

async function currentSettings() {
  // Rejoin the exact thread without overriding account, model or permissions.
  const response = await request('thread/resume', { threadId, excludeTurns: true });
  verifyThread(response.thread);
  const current = settings(response);
  if (expectedPermissions) {
    if (!isDeepStrictEqual(permissions(current), expectedPermissions)) {
      throw Error('[native_permissions_unconfirmed] 原线程权限已变化，未发送');
    }
    if (!isDeepStrictEqual(modelOptions(current), expectedModel)) {
      throw Error('托管模型或付费选项已变化，未发送');
    }
  }
  return current;
}

function permissions(current) {
  return { activePermissionProfile: current.activePermissionProfile ?? null,
    sandbox: current.sandboxPolicy ?? null, approvalPolicy: current.approvalPolicy ?? null };
}

function modelOptions(current) {
  const tier = current.serviceTier;
  return { model: current.model, effort: current.effort ?? null,
    serviceTier: tier == null || tier === 'default' ? 'standard' : tier };
}

function requireFullAccess(current) {
  if (current.approvalPolicy !== 'never' || current.sandboxPolicy?.type !== 'dangerFullAccess'
      || current.activePermissionProfile && current.activePermissionProfile.id !== ':danger-full-access') {
    throw Error('[native_permissions_unconfirmed] ChatGPT 桌面未确认原线程的全权限设置');
  }
}

function publish(thread, threadSettings) {
  emit({ method: 'linger/sharedSnapshot', params: {
    threadId, active: thread.status.type === 'active', threadSettings,
  }});
}

async function attach(params) {
  threadId = params.threadId;
  cwd = realpathSync(params.cwd);
  rolloutPath = params.rolloutPath ? realpathSync(params.rolloutPath) : null;
  account = params.account;
  expectedPermissions = params.expectedPermissions;
  expectedModel = params.expectedModel;
  // A restarted desktop may not have loaded the original thread. Only an
  // enrolled task with a verified owner can rejoin it. Plain preflight cannot.
  const resumeOwner = params.readOnly && params.resumeOwner;
  let [thread] = await Promise.all([readThread(!!resumeOwner), verifyAccount()]);
  if (thread.status.type === 'notLoaded') await verifyAccount(resumeOwner);
  const threadSettings = await currentSettings();
  if (thread.status.type === 'notLoaded') thread = await readThread();
  if (!params.readOnly && !expectedPermissions) requireFullAccess(threadSettings);
  publish(thread, threadSettings);
  timer = setInterval(async () => {
    if (polling) return;
    polling = true;
    try {
      publish(await readThread());
    } catch {
      disconnect();
    } finally {
      polling = false;
    }
  }, 1000);
  return { threadId, cwd, active: thread.status.type === 'active', threadSettings };
}

async function readTurn(receipt) {
  let cursor;
  const seen = new Set();
  for (let page = 0; page < 6; page++) {
    const result = await request('thread/turns/list', {
      threadId, cursor, limit: 4, sortDirection: 'desc', itemsView: 'full',
    }, receipt);
    if (result.turn || !result.nextCursor || seen.has(result.nextCursor)) return result.turn || null;
    cursor = result.nextCursor;
    seen.add(cursor);
  }
  return null;
}

async function startTurn({ clientUserMessageId, input }) {
  try {
    const [thread, queued, current] = await Promise.all([
      readThread(), request('thread/queue/list', { threadId, limit: 1 }), currentSettings(), verifyAccount(),
    ]);
    if (!expectedPermissions) requireFullAccess(current);
    if (thread.status.type !== 'idle' || !Array.isArray(queued.data) || queued.data.length) {
      throw Error('[native_busy] 原线程正在执行或已有排队消息');
    }
  } catch (error) {
    error.notSent = true;
    throw error;
  }
  // Queue admission cannot steer a turn that starts concurrently in the desktop.
  // Keep the same client ID across queue admission, explicit start and history.
  let submission;
  try {
    submission = (await request('thread/queue/add', { threadId, clientUserMessageId, input })).queuedSubmission;
  } catch (error) {
    // A missing response can still mean the item is queued. Only read it back.
    if ([-32601, -32602].includes(error.code)) {
      error.notSent = true;
      throw error;
    }
    const { data } = await request('thread/queue/list', { threadId, limit: 1 });
    submission = data?.[0];
  }
  if (submission?.id && submission.clientUserMessageId === clientUserMessageId) {
    try {
      const started = await request('thread/queue/start', { threadId, queuedSubmissionId: submission.id });
      if (started.turn?.id) return started;
    } catch {
      // The owner may have auto-started the exact queued item.
    }
  }
  const turn = await readTurn({ clientUserMessageId });
  if (turn?.id) return { turn };
  throw Error('ChatGPT 已接收排队请求，原线程尚未确认开始处理');
}

async function control(method, params) {
  if (method === 'linger/attach' && !threadId) return attach(params);
  if (!threadId || params.threadId !== threadId) {
    const error = Error('ChatGPT 桌面连接未绑定原线程');
    error.notSent = true;
    throw error;
  }
  switch (method) {
    case 'turn/start': return startTurn(params);
    case 'linger/readTurn': return { threadId, turn: await readTurn(params) };
    case 'thread/settings/update': {
      if (expectedPermissions) throw Error('托管期间不能修改原线程设置');
      await verifyAccount();
      await readThread();
      requireFullAccess(await currentSettings());
      await request(method, params);
      const next = await currentSettings();
      emit({ method: 'thread/settings/updated', params: { threadId, threadSettings: next } });
      return {};
    }
    case 'linger/probe': {
      const [thread] = await Promise.all([readThread(), verifyAccount()]);
      const current = await currentSettings();
      const active = thread.status.type === 'active';
      let turnId = null;
      if (active) {
        const { data } = await request('thread/turns/list', { threadId, limit: 1, itemsView: 'summary' });
        if (data?.[0]?.status === 'inProgress') turnId = data[0].id;
      }
      return { threadId, cwd, active, turnId, modelOptions: modelOptions(current), permissions: permissions(current) };
    }
    case 'turn/interrupt': {
      await request(method, { threadId, turnId: params.turnId });
      const thread = await readThread();
      const { data } = await request('thread/turns/list', { threadId, limit: 1, itemsView: 'summary' });
      return { turnId: params.turnId, remoteConfirmed: thread.status.type === 'idle'
        && data?.[0]?.id === params.turnId && ['interrupted', 'failed', 'completed'].includes(data[0].status) };
    }
    default: throw Error('ChatGPT 桌面连接不支持此操作');
  }
}

let serial = Promise.resolve();
const lines = readline.createInterface({ input: process.stdin });
lines.on('line', line => {
  serial = serial.then(async () => {
    const { id, method, params } = JSON.parse(line);
    try {
      emit({ id, result: await control(method, params) });
    } catch (error) {
      const deliveryUnknown = method === 'turn/start' && !error.notSent;
      emit({ id, error: { code: -32000, message: error.message, data: { deliveryUnknown } } });
    }
  });
});
lines.on('close', disconnect);
