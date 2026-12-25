const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

(async () => {
  const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-antigravity-environment.js'), 'utf8');
  const {
    createAntigravityEnvironment,
    createAntigravityQuotaEnvironment,
    isAntigravityConnectionError,
  } = await import('data:text/javascript;base64,' + Buffer.from(source).toString('base64'));

  assert.equal(isAntigravityConnectionError('Antigravity 本机连接不可用，请在顶部环境检测中修复连接后重试。'), true);
  assert.equal(isAntigravityConnectionError('Antigravity 主页面不可用'), true);
  assert.equal(isAntigravityConnectionError('Antigravity 读取共享额度失败：未登录'), false);

  const down = { connected: false, running: true, installed: true, restartRequired: true, canRepair: true, message: 'Antigravity 已在运行但未启用本机调试连接' };
  function fixture(overrides = {}) {
    const calls = [], notices = [];
    let connectedEvents = 0;
    let status = down;
    const controller = createAntigravityEnvironment({
      ref: value => ({ value }),
      confirm: () => false,
      notify: (...args) => notices.push(args),
      onConnected: () => { connectedEvents++; },
      invoke: async (cmd, args) => {
        calls.push([cmd, args]);
        if (cmd.endsWith('_repair')) status = { connected: true, running: true, installed: true, canRepair: false };
        return status;
      },
      ...overrides,
    });
    return { controller, calls, notices, get connectedEvents() { return connectedEvents; } };
  }

  // Running without debug port: never auto-restarts; cancel does not call repair.
  const cancelled = fixture();
  await cancelled.controller.refresh();
  assert.equal(cancelled.controller.row().short, '需要重启以恢复连接');
  assert.equal(cancelled.controller.row().actionLabel, '重启并修复');
  assert.equal(cancelled.calls.filter(([cmd]) => cmd.endsWith('_repair')).length, 0);
  await cancelled.controller.repair();
  assert.equal(cancelled.calls.filter(([cmd]) => cmd.endsWith('_repair')).length, 0, 'cancel must not restart');

  // Confirmed restart shares one repair across double clicks and fires onConnected once.
  const accepted = fixture({ confirm: () => true });
  const firstRepair = accepted.controller.repair();
  assert.equal(accepted.controller.row().short, '正在恢复连接', 'a click gives immediate feedback');
  await Promise.all([firstRepair, accepted.controller.repair()]);
  assert.equal(accepted.calls.filter(([cmd]) => cmd.endsWith('_repair')).length, 1, 'double clicks share one repair');
  assert.equal(accepted.calls.find(([cmd]) => cmd.endsWith('_repair'))[1].confirmRestart, true);
  assert.equal(accepted.controller.row().short, '已连接');
  assert.equal(accepted.connectedEvents, 1, 'successful repair refreshes quota/models once');

  // Manual failure stays visible across polling until retried or connected.
  const failure = fixture({
    confirm: () => true,
    invoke: async cmd => {
      if (cmd.endsWith('_repair')) throw Error('client refused to quit');
      return down;
    },
  });
  await failure.controller.repair();
  assert.equal(failure.controller.state.value.repairing, false);
  assert.equal(failure.controller.row().actionable, true, 'failed repair can be retried');
  assert.equal(failure.notices[0][1], 'error');
  assert.equal(failure.controller.row().short, '修复未完成，点击重试');
  assert.match(failure.controller.row().detail, /client refused to quit/);
  await failure.controller.refresh();
  assert.equal(failure.controller.row().short, '修复未完成，点击重试', 'polling must not hide a failed restart');

  // Busy client warns instead of failing silently.
  const blocked = fixture({ invoke: async () => ({ ...down, canRepair: false, busy: true, message: 'Antigravity 正在处理任务，请完成后再修复' }) });
  await blocked.controller.repair();
  assert.match(blocked.notices[0][0], /正在处理任务/);
  assert.equal(blocked.notices[0][1], 'warning');
  assert.equal(blocked.controller.row().tone, 'idle');

  // Disposed headers ignore late status.
  let resolveStatus;
  const stale = fixture({ invoke: () => new Promise(resolve => { resolveStatus = resolve; }) });
  const first = stale.controller.refresh();
  const second = stale.controller.refresh();
  await Promise.resolve();
  stale.controller.dispose();
  resolveStatus({ connected: true });
  await Promise.all([first, second]);
  assert.equal(stale.controller.state.value.status, null, 'unmounted headers ignore late status');

  // Timed-out status checks release loading and stay retryable.
  const timers = { setTimeout: global.setTimeout, clearTimeout: global.clearTimeout };
  try {
    let expire;
    global.setTimeout = callback => { expire = callback; return 1; };
    global.clearTimeout = () => {};
    const hung = fixture({ invoke: () => new Promise(() => {}) });
    const checking = hung.controller.refresh();
    expire();
    await checking;
    assert.equal(hung.controller.state.value.checking, false);
    assert.match(hung.controller.row().detail, /超时/);
    assert.equal(hung.controller.row().disabled, false);
    assert.equal(hung.controller.row().actionLabel, '重新检查');
    assert.equal(hung.controller.row().actionable, true);
  } finally { Object.assign(global, timers); }

  // Cold start (not running) auto-repairs silently, verifies status, and notifies onConnected.
  const cold = { connected: false, running: false, installed: true, restartRequired: false, canRepair: true };
  const automatic = fixture({
    invoke: async (cmd, args) => {
      automatic.calls.push([cmd, args]);
      if (cmd.endsWith('_repair')) return { connected: true, running: true, installed: true, canRepair: false };
      return automatic.calls.some(([c]) => c.endsWith('_repair'))
        ? { connected: true, running: true, installed: true, canRepair: false }
        : cold;
    },
  });
  const coldCheck = automatic.controller.refresh();
  assert.equal(automatic.controller.row().tone, 'loading');
  await coldCheck;
  assert.equal(automatic.controller.row().tone, 'ok');
  assert.equal(automatic.calls.filter(([cmd]) => cmd.endsWith('_repair')).length, 1);
  assert.equal(automatic.calls.find(([cmd]) => cmd.endsWith('_repair'))[1].confirmRestart, false);
  assert.deepEqual(automatic.notices, [], 'automatic cold-launch recovery is silent');
  assert.equal(automatic.connectedEvents, 1);

  // Bounded automatic retry budget (max 2 attempts, 60s cooldown).
  let clock = 0, repairs = 0;
  const limited = fixture({
    now: () => clock,
    invoke: async cmd => {
      if (cmd.endsWith('_repair')) { repairs++; throw Error('cannot launch'); }
      return cold;
    },
  });
  await limited.controller.refresh();
  assert.equal(limited.controller.row().tone, 'error');
  await limited.controller.refresh();
  assert.equal(repairs, 1, 'repeated checks inside cooldown do not re-run repair');
  clock = 60001;
  await limited.controller.refresh();
  clock = 120002;
  await limited.controller.refresh();
  assert.equal(repairs, 2, 'one incident has a bounded retry budget');

  // Inactive engine never probes or launches Antigravity.
  const inactive = fixture({ isActive: () => false });
  await inactive.controller.refresh();
  await inactive.controller.repair();
  assert.equal(inactive.calls.length, 0);

  // Client scoping in AppShell.
  const app = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
  const start = app.indexOf('function lingerEnvItemsForClient(');
  const end = app.indexOf('function lingerEnvSummaryOf(', start);
  const filter = new Function(app.slice(start, end) + ';return lingerEnvItemsForClient;')();
  const items = ['bridge', 'rules', 'mcp', 'patch', 'chatgpt-connection', 'chatgpt-quota', 'antigravity-connection', 'antigravity-quota'].map(id => ({ id }));
  assert.deepEqual(filter('antigravity', items).map(x => x.id), ['antigravity-connection', 'antigravity-quota']);
  assert.deepEqual(filter('chatgpt', items).map(x => x.id), ['chatgpt-connection', 'chatgpt-quota']);
  assert.deepEqual(filter('cursor', items).map(x => x.id), ['rules', 'mcp', 'patch']);
  assert.deepEqual(filter('grok', items).map(x => x.id), []);
  for (const engine of ['cursor','grok','grok-bot','kiro']) {
    const scoped = [...items, { id:'provider-quota', engine }];
    assert.ok(filter(engine, scoped).some(item=>item.id==='provider-quota'));
    assert.ok(!filter('antigravity', scoped).some(item=>item.id==='provider-quota'));
  }

  // Antigravity quota controller deduplication & chained repair.
  const connError = 'Antigravity 本机连接不可用，请在顶部环境检测中修复连接后重试。';
  const quotaConnDown = { antigravity: { error: connError } };
  const quotaOk = { antigravity: { ok: true, usedPercent: 25, updatedAt: 42, error: null } };
  function quotaFixture({ snapshots = [quotaOk], status = down, confirm = () => true, isConnectionHandled = () => false, ...overrides } = {}) {
    const calls = [], notices = [], published = [];
    let reads = 0;
    const controller = createAntigravityQuotaEnvironment({
      ref: value => ({ value }),
      initialQuota: quotaConnDown,
      confirm,
      isConnectionHandled,
      notify: (...args) => notices.push(args),
      publish: quota => published.push(quota),
      invoke: async (command, args) => {
        calls.push([command, args]);
        if (command === 'linger_antigravity_quota_refresh') return snapshots[Math.min(reads++, snapshots.length - 1)];
        if (command === 'linger_antigravity_environment_status') return status;
        if (command === 'linger_antigravity_environment_repair') return { connected: true };
        throw Error('unexpected command: ' + command);
      },
      ...overrides,
    });
    return { controller, calls, notices, published };
  }

  // Connection error defers to antigravity-connection row when connection is down/checking.
  const deferred = quotaFixture({ isConnectionHandled: () => true });
  assert.equal(deferred.controller.row().tone, 'idle', 'connection error must not duplicate antigravity-connection');
  assert.equal(deferred.controller.row().actionable, false);

  // Non-connection error still surfaces even if connection state is uncertain.
  const nonConn = quotaFixture({
    initialQuota: { antigravity: { error: 'Antigravity 读取共享额度失败：未登录' } },
    snapshots: [{ antigravity: { error: 'Antigravity 读取共享额度失败：未登录' } }],
    isConnectionHandled: () => true,
  });
  assert.equal(nonConn.controller.row().tone, 'warn');
  assert.equal(nonConn.controller.row().actionable, true);
  await nonConn.controller.repair();
  assert.equal(nonConn.calls.length, 1, 'non-connection quota errors do not restart Antigravity');
  assert.equal(nonConn.controller.row().actionLabel, '重试');
  assert.match(nonConn.controller.row().short, /修复未完成/);
  nonConn.controller.accept({ chatgpt: { ok: true } });
  assert.match(nonConn.controller.row().detail, /未登录/);
  const malformed = quotaFixture({ snapshots: [{ antigravity: { ok: false, updatedAt: 42 } }] });
  await malformed.controller.repair();
  assert.match(malformed.controller.row().detail, /未读取到有效/);
  assert.equal(malformed.notices[0][1], 'error');

  // Connection error repair from quota row restarts when confirmed and refreshes quota.
  const quotaRestart = quotaFixture({ snapshots: [quotaConnDown, quotaOk] });
  await quotaRestart.controller.repair();
  assert.equal(quotaRestart.calls.filter(([cmd]) => cmd === 'linger_antigravity_quota_refresh').length, 2);
  assert.equal(quotaRestart.calls.find(([cmd]) => cmd === 'linger_antigravity_environment_repair')[1].confirmRestart, true);
  assert.equal(quotaRestart.controller.row().tone, 'ok');
  assert.equal(quotaRestart.published[quotaRestart.published.length - 1], quotaOk);

  // Cold launch from quota repair never asks for restart confirmation.
  const quotaCold = quotaFixture({
    snapshots: [quotaConnDown, quotaOk],
    status: cold,
    confirm: () => { throw Error('cold launch must not ask to restart'); },
  });
  await quotaCold.controller.repair();
  assert.equal(quotaCold.calls.find(([cmd]) => cmd === 'linger_antigravity_environment_repair')[1].confirmRestart, false);

  // Desktop quota view defers Antigravity errors to the unified environment menu.
  const quotaSource = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-quota.js'), 'utf8');
  const sandbox = {
    window: { __lingerQuotaSmoke: true, addEventListener() {}, dispatchEvent() {} },
    document: { createElement: () => ({ className: '', hidden: false, addEventListener() {}, appendChild() {}, replaceChildren() {} }), querySelector: () => null, addEventListener() {} },
    localStorage: { getItem: () => 'antigravity' },
    CustomEvent: function (type, init) { return { type, detail: init?.detail }; },
    setInterval: () => 0,
    clearInterval() {},
  };
  vm.runInNewContext(quotaSource, sandbox);
  const view = sandbox.window.__lingerQuotaView;
  const antiErr = view('antigravity', { antigravity: { error: connError } });
  assert.equal(antiErr.tone, '', 'Antigravity quota ring does not paint duplicate red error');
  assert.equal(antiErr.error, '', 'Antigravity quota popover defers error text to environment check');
  assert.ok(antiErr.notes.some(n => n.includes('环境检测')), 'Antigravity quota popover points to environment check');
  const kiroErr = view('kiro', { kiro: { error: 'kiro failed' } });
  assert.equal(kiroErr.tone, 'linger-quota--error', 'other clients retain existing quota error behavior');
  assert.equal(kiroErr.error, 'kiro failed');

  console.log('Antigravity environment: scoped status, silent cold-start, restart confirm/cancel, deduplication, quota deferral and disposal passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
