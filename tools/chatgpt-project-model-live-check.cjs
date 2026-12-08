// Save project-draft settings while another controller owns the desktop lock.
// Only a temporary Linger draft is changed; never sends or navigates ChatGPT.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { mainPage } = require('./desktop-cdp.cjs');

async function holdDesktopLock(port) {
  const file = path.join(process.env.LOCALAPPDATA, 'LingerDesktopControl', `chatgpt-${port}.desktop.lock`);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const child = spawn('python', ['-c', [
    'import sys,msvcrt',
    'f=open(sys.argv[1],"a+b")',
    'f.seek(0)',
    'msvcrt.locking(f.fileno(),msvcrt.LK_NBLCK,1)',
    'print("locked",flush=True)',
    'sys.stdin.readline()',
  ].join(';'), file], { windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
  let error = '';
  child.stderr.on('data', data => { error += data; });
  const timeout = setTimeout(() => child.kill(), 60000);
  const exited = once(child, 'exit');
  try {
    await Promise.race([
      once(child.stdout, 'data').then(([data]) => assert.equal(String(data).trim(), 'locked')),
      exited.then(() => { throw Error('Cannot acquire the test desktop lock: ' + error.trim()); }),
    ]);
  } catch (error) {
    clearTimeout(timeout);
    child.kill();
    throw error;
  }
  return async () => {
    child.stdin.end('\n');
    await exited;
    clearTimeout(timeout);
  };
}

(async () => {
  assert.equal(process.platform, 'win32', 'This lock regression uses Windows msvcrt');
  const page = await mainPage();
  const evaluate = (fn, ...args) => page.evaluate('(' + fn.toString() + ')(...' + JSON.stringify(args) + ')');
  const invoke = async (cmd, payload = {}) => {
    const result = await evaluate((cmd, payload) => window.__TAURI_INTERNALS__.invoke(cmd, payload)
      .then(value => ({ value }), error => ({ error: String(error) })), cmd, payload);
    if (result.error) throw Error(cmd + ': ' + result.error);
    return result.value;
  };
  let before, created, release;
  try {
    before = await invoke('get_state');
    const project = before.sessions.find(row => row.id === before.activeSessionId && row.platform === 'chatgpt' && row.workspace) ||
      before.sessions.find(row => row.platform === 'chatgpt' && row.workspace);
    assert.ok(project, 'An existing ChatGPT project supplies the group directory');
    created = await invoke('linger_create_chatgpt_desktop_session', { cwd: project.workspace });
    assert.equal(created.draft, true);
    assert.equal(created.threadId, '');
    const sid = created.sessionId;
    const catalog = await invoke('linger_get_session_model', { sessionId: sid });
    const row = catalog.models.find(row => row.id !== catalog.model && row.efforts?.length && row.params?.some(def => def.id === 'serviceTier')) ||
      catalog.models.find(row => row.efforts?.length && row.params?.some(def => def.id === 'serviceTier'));
    assert.ok(row, 'A model supports reasoning and speed');
    const speeds = row.params.find(def => def.id === 'serviceTier').values;
    const options = { sessionId: sid, model: row.id, effort: row.efforts[0].id,
      modelParams: [{ id: 'serviceTier', value: speeds[0].value }] };
    release = await holdDesktopLock(process.env.LINGER_CHATGPT_CDP_PORT || 9334);

    const pc = await invoke('linger_set_session_model', options);
    const check = (result, choice) => {
      assert.equal(result.ok, true);
      assert.equal(result.applied, false, 'An unbound draft must not claim desktop application');
      assert.equal(result.pending, true);
      assert.equal(result.pendingReason, 'no-thread');
      assert.equal(result.model, choice.model);
      assert.equal(result.effort, choice.effort);
      assert.deepEqual(result.params, choice.modelParams);
    };
    check(pc, options);

    const settings = JSON.parse(fs.readFileSync(path.join(process.env.APPDATA, 'com.linger.app/settings.json'), 'utf8'));
    const origin = 'http://127.0.0.1:' + settings.mobileSyncPort;
    const mobileOptions = { ...options, effort: row.efforts.at(-1).id,
      modelParams: [{ id: 'serviceTier', value: speeds.at(-1).value }] };
    const response = await fetch(origin + '/api/session-model?k=' + encodeURIComponent(settings.mobileSyncToken), {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(mobileOptions),
      signal: AbortSignal.timeout(20000),
    });
    const mobile = await response.json();
    assert.equal(response.status, 200, mobile.error);
    check(mobile, mobileOptions);

    const rejected = await invoke('linger_set_session_model', { ...options, model: 'missing-regression-model' }).then(
      () => false, () => true);
    assert.equal(rejected, true, 'Invalid models are still rejected');
    const snapshot = await invoke('linger_get_session_model', { sessionId: sid });
    assert.equal(snapshot.model, mobileOptions.model);
    assert.equal(snapshot.effort, mobileOptions.effort);
    assert.deepEqual(snapshot.params, mobileOptions.modelParams);
    assert.equal(snapshot.applied, false);
    assert.equal(snapshot.pending, true);
    const state = await invoke('get_state');
    const saved = state.sessions.find(row => row.id === sid);
    assert.equal(saved.preferredModel, mobileOptions.model);
    assert.equal(saved.preferredEffort, mobileOptions.effort);
    assert.equal(saved.preferredServiceTier, mobileOptions.modelParams[0].value);
    assert.equal(saved.pageThreadId, '');
    assert.equal(saved.messages.length, 0);
    console.log(JSON.stringify({ ok: true, desktopLockHeld: true, pcSaved: true, mobileSaved: true,
      invalidModelRejected: true, pendingPersisted: true, promptsSent: 0, desktopSettingsChanged: false }));
  } finally {
    if (release) await release();
    if (created) await invoke('delete_session', { id: created.sessionId });
    if (before) await invoke('set_active_session', { id: before.activeSessionId });
    page.close();
  }
})().catch(error => { console.error(error.stack || String(error)); process.exitCode = 1; });
