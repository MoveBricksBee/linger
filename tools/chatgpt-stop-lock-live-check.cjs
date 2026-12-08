// Real PC IPC and phone HTTP cancellation with native and desktop locks held.
// Creates only disposable Linger drafts/waits; sends no model prompts or desktop clicks.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { mainPage } = require('./desktop-cdp.cjs');

const expectBlocked = process.argv.includes('--expect-blocked');
const port = Number(process.env.LINGER_CHATGPT_CDP_PORT || 9334);
const control = path.join(process.env.LOCALAPPDATA, 'LingerDesktopControl');
const nativeLock = path.join(control, `chatgpt-${port}.lock`);
const desktopLock = path.join(control, `chatgpt-${port}.desktop.lock`);

async function hold(file, allowExisting = false) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const child = spawn('python', ['-c', [
    'import sys,msvcrt',
    'f=open(sys.argv[1],"a+b");f.seek(0)',
    'try: msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)',
    'except OSError:',
    ' print("busy",flush=True);sys.exit(0)',
    'print("locked",flush=True)',
    'sys.stdin.readline()',
  ].join('\n'), file], { windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  let error = '';
  child.stderr.on('data', data => { error += data; });
  const exited = once(child, 'exit');
  const watchdog = setTimeout(() => child.kill(), 120000);
  let first;
  try {
    first = await Promise.race([
      once(child.stdout, 'data').then(([data]) => String(data).trim()),
      exited.then(() => { throw Error('Lock helper exited: ' + error); }),
    ]);
    assert.ok(first === 'locked' || (allowExisting && first === 'busy'),
      'Cannot hold ' + path.basename(file) + ': ' + first + ' ' + error);
  } catch (error) {
    clearTimeout(watchdog);
    child.kill();
    throw error;
  }
  if (first === 'busy') {
    await exited;
    clearTimeout(watchdog);
    return { external: true, release: async () => {} };
  }
  return { external: false, release: async () => {
    child.stdin.end('\n');
    await exited;
    clearTimeout(watchdog);
  } };
}

async function until(read, accept, label, timeout = 12000) {
  const deadline = Date.now() + timeout;
  let value;
  do {
    value = await read();
    if (accept(value)) return value;
    await new Promise(resolve => setTimeout(resolve, 100));
  } while (Date.now() < deadline);
  throw Error('Timed out waiting for ' + label);
}

(async () => {
  assert.equal(process.platform, 'win32');
  const page = await mainPage();
  const invoke = async (command, args = {}) => {
    const projection = command === 'get_state'
      ? '.then(state => ({activeSessionId:state.activeSessionId,sessions:state.sessions.map(({id,platform,workspace})=>({id,platform,workspace})),waitSnapshot:{sessionRuntimeStatuses:state.waitSnapshot?.sessionRuntimeStatuses}}))'
      : '';
    const result = await page.evaluate(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)},${JSON.stringify(args)})${projection}.then(value=>({value}),error=>({error:String(error)}))`);
    if (result.error) throw Error(command + ': ' + result.error);
    return result.value;
  };
  const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
  const api = async (route, body) => {
    const response = await fetch(`http://127.0.0.1:${settings.mobileSyncPort}${route}?k=${encodeURIComponent(settings.mobileSyncToken)}`,
      { method: body ? 'POST' : 'GET', ...(body ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) } : {}),
        signal: AbortSignal.timeout(15000) });
    return { status: response.status, body: await response.json() };
  };
  let before, socket, native, desktop;
  const created = [], frames = [], results = [];
  const status = (state, sid) => state.waitSnapshot?.sessionRuntimeStatuses?.[sid]?.status || 'offline';
  try {
    before = await invoke('get_state');
    const project = before.sessions.find(row => row.platform === 'chatgpt' && row.workspace);
    assert.ok(project, 'An existing project supplies a validated workspace');
    native = await hold(nativeLock, true);
    desktop = await hold(desktopLock);
    const bridgePort = Number(fs.readFileSync(path.join(os.homedir(), '.cursor/linger-bridge.port'), 'utf8').trim());
    socket = net.createConnection({ host: '127.0.0.1', port: bridgePort });
    socket.setEncoding('utf8');
    let buffer = '';
    socket.on('data', data => {
      buffer += data;
      let end;
      while ((end = buffer.indexOf('\n')) >= 0) {
        const line = buffer.slice(0, end); buffer = buffer.slice(end + 1);
        if (line.trim()) frames.push(JSON.parse(line));
      }
    });
    socket.on('error', () => {});
    await once(socket, 'connect');
    const send = (type, payload) => socket.write(JSON.stringify({ type, payload }) + '\n');
    send('bridgeHello', { pid: process.pid, cwd: project.workspace, cwdSource: 'workspaceFolders' });
    async function draft() {
      const row = await invoke('linger_create_chatgpt_desktop_session', { cwd: project.workspace });
      created.push(row.sessionId);
      return row.sessionId;
    }
    async function waiting(sid, tag) {
      const requestId = `lock-regression-${process.pid}-${tag}`;
      send('waitRequest', { requestId, sessionId: sid, mcpClient: 'chatgpt', message: '中断锁回归：临时等待', followups: [] });
      await until(() => invoke('get_state'), state => status(state, sid) === 'waitingUser', 'the disposable wait');
      return requestId;
    }
    async function stopped(sid, requestId) {
      await until(() => invoke('get_state'), state => status(state, sid) === 'offline', 'PC offline state');
      await until(() => api('/api/state'), value => status(value.body, sid) === 'offline', 'phone offline state');
      await until(() => Promise.resolve(frames), rows => rows.some(frame =>
        frame.type === 'waitCancel' && frame.payload?.requestId === requestId && frame.payload?.silent === true), 'silent wait cancellation');
      const renewal = requestId + '-renewal';
      send('waitRequest', { requestId: renewal, sessionId: sid, mcpClient: 'chatgpt', message: '中断锁回归：临时等待' });
      await until(() => Promise.resolve(frames), rows => rows.some(frame =>
        frame.type === 'waitCancel' && frame.payload?.requestId === renewal), 'rejected post-stop renewal');
      assert.equal(status(await invoke('get_state'), sid), 'offline');
    }
    for (const client of ['pc', 'phone']) {
      const sid = await draft();
      const requestId = await waiting(sid, client);
      let value, error;
      try {
        if (client === 'pc') value = await invoke('stop_session', { sessionId: sid });
        else {
          const response = await api('/api/stop', { sessionId: sid });
          if (response.status !== 200) throw Error(response.body.error);
          value = response.body;
        }
      } catch (caught) { error = String(caught); }
      if (expectBlocked) {
        assert.match(error || '', /独占|开发小组|桌面正在/,
          'The old build reproduces lock-blocked cancellation: ' + JSON.stringify({client, error, value}));
        assert.equal(status(await invoke('get_state'), sid), 'waitingUser');
        results.push({ client, blockedAsExpected: true, error });
      } else {
        assert.equal(error, undefined, error);
        assert.equal(value.ok, true);
        assert.equal(value.aborted, true);
        await stopped(sid, requestId);
        const idle = await invoke('stop_session', { sessionId: sid });
        assert.equal(idle.skipped, true, 'Stopping an idle draft must also bypass locks');
        results.push({ client, stopped: true, desktopAndPhoneOffline: true, renewalBlocked: true });
      }
    }
    // The same locks must not prevent purely local preferences or model capability reads.
    const sid = await draft();
    const catalog = await invoke('linger_get_session_model', { sessionId: sid });
    const choice = catalog.models.find(row => row.efforts?.length && row.params?.some(p => p.id === 'serviceTier'));
    assert.ok(choice);
    const params = [{ id: 'serviceTier', value: choice.params.find(p => p.id === 'serviceTier').values[0].value }];
    const saved = await invoke('linger_set_session_model', { sessionId: sid, model: choice.id, effort: choice.efforts[0].id, modelParams: params });
    assert.equal(saved.ok, true);
    assert.equal(saved.pending, true);
    assert.equal(saved.applied, false);
    const phoneState = await api('/api/state');
    assert.equal(phoneState.status, 200);
    if (native.external) {
      const probe = await hold(nativeLock, true);
      const remainedLocked = probe.external;
      await probe.release();
      assert.equal(remainedLocked, true, 'The external native owner remained locked throughout the regression');
    }
    const report = { ok: true, expectedOldFailure: expectBlocked, nativeLockHeld: true, desktopLockHeld: true,
      externalNativeOwner: native.external, cases: results, draftSettingsSaved: true, modelCatalogReadable: true,
      modelPromptsSent: 0, desktopClicks: 0 };
    console.log(JSON.stringify(report));
  } finally {
    if (socket) socket.destroy();
    if (desktop) await desktop.release();
    if (native) await native.release();
    for (const id of created) await invoke('delete_session', { id });
    if (before) {
      await invoke('set_active_session', { id: before.activeSessionId });
      const after = await invoke('get_state');
      const originalIds = new Set(after.sessions.map(row => row.id));
      assert.ok(before.sessions.every(row => originalIds.has(row.id)), 'All original sessions are preserved');
      assert.ok(created.every(id => !originalIds.has(id)), 'Disposable sessions are removed');
    }
    page.close();
  }
})().catch(error => { console.error(error.stack || String(error)); process.exitCode = 1; });
