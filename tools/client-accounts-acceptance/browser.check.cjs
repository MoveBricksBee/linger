'use strict';

const assert = require('node:assert/strict');
const { after, before, test } = require('node:test');
const { clients, openFixture, openPicker, current, feedback, visible, click, ready } = require('./browser-fixture.cjs');

let fixture;
before(async () => { fixture = await openFixture({ automaticClaude: true }); });
after(async () => { await fixture?.close(); });

async function choose(page, name) {
  const item = await openPicker(page, name);
  assert.ok(item, `${name} is in the client picker`);
  if (item.disabled) await page.keyboard.press('Escape');
  assert.equal(item.disabled, false, `${name} can be opened in account management`);
  await item.element.click();
  await ready(page);
}

function verifySelectCommand(clientId, id) {
  const update = fixture.requests.findLast(request => request.command.action === 'select');
  assert.equal(update.surface, 'phone');
  assert.equal(update.command.clientId, clientId);
  assert.equal(update.command.id, id);
  assert.equal(update.command.revision, 1);
  assert.equal(Object.hasOwn(update.command, 'path'), false);
}

async function exerciseManualSwitch(clientId, name) {
  const { desktop, phone, states, reject, requests } = fixture;
  await choose(desktop, name);
  await choose(phone, name);
  for (const surface of ['desktop', 'phone']) {
    assert.ok(requests.some(request => request.surface === surface &&
      request.command.action === 'list' && request.command.clientId === clientId));
  }
  assert.equal(await current(desktop), `${clientId} fixture A`);
  assert.equal(await current(phone), `${clientId} fixture A`);

  reject.add(clientId);
  try {
    await click(phone, '[data-account-id=B]');
    verifySelectCommand(clientId, 'B');
    assert.equal(await current(phone), `${clientId} fixture A`);
    assert.match(await feedback(phone), /身份/);
    assert.equal(states.get(clientId).revision, 1);
  } finally {
    reject.delete(clientId);
  }
  await click(phone, '[data-account-id=B]');
  verifySelectCommand(clientId, 'B');
  assert.equal(await current(phone), `${clientId} fixture B`);

  // The desktop still holds its previous revision. A conflicting choice must
  // surface the conflict and load the last confirmed account from the host.
  await click(desktop, '[data-account-id=C]');
  assert.equal(await current(desktop), `${clientId} fixture B`);
  assert.match(await feedback(desktop), /已改变|刷新/);
  await click(desktop, '.linger-account-refresh');
  assert.equal(await current(desktop), `${clientId} fixture B`);
  assert.equal(states.get('chatgpt').activeId, 'A');
}

test('existing Claude manual switching detects a rejected identity and a stale revision', async () => {
  await exerciseManualSwitch('claude', 'Claude Code');
  assert.equal(await visible(fixture.phone, '.linger-account-import-trigger'), false);
  assert.equal(await visible(fixture.desktop, '.linger-account-import-trigger'), true);
});

test('a paired phone never displays an account list returned for a different client', async () => {
  fixture.foreign.add('claude');
  try {
    await click(fixture.phone, '.linger-account-refresh');
    assert.equal(await current(fixture.phone), null);
    assert.equal(await visible(fixture.phone, '.linger-account-select'), false);
    assert.ok((await feedback(fixture.phone)).trim());
  } finally {
    fixture.foreign.delete('claude');
    await click(fixture.phone, '.linger-account-refresh');
  }
  assert.equal(await current(fixture.phone), 'claude fixture B');
});

test('the Codex quota preference is available on both surfaces', async () => {
  for (const page of [fixture.desktop, fixture.phone]) {
    await choose(page, 'ChatGPT');
    assert.equal(await visible(page, '.linger-client-accounts-auto'), true);
    assert.equal(await current(page), 'chatgpt fixture A');
    assert.match(await page.$eval('.linger-account-context + .linger-account-scope', n => n.textContent), /已有会话仍绑定原账号/);
    assert.equal(await visible(page, '.linger-account-auto-help'), true);
    assert.match(await page.$eval('.linger-account-auto-help', n => n.textContent), /不迁移已有会话，也不自动重发/);
  }
});

test('a Claude host with verified quota capability can save switching and backup order from a paired phone', async () => {
  const { desktop, phone, states, requests } = fixture;
  await choose(desktop, 'Claude Code');
  await choose(phone, 'Claude Code');
  for (const page of [desktop, phone]) {
    assert.equal(await visible(page, '.linger-client-accounts-auto'), true, 'the host advertised automatic switching for Claude Code');
  }
  await click(phone, '.linger-account-auto-copy');
  assert.ok(requests.some(request => request.surface === 'phone' && request.command.action === 'auto' &&
    request.command.clientId === 'claude' && request.command.enabled === true));
  assert.equal(states.get('claude').automatic, true);
  await click(phone, '.linger-account-adjust');
  await click(phone, '[data-row-id=C] button[aria-label^=上移]');
  await click(phone, '.linger-account-order-actions .linger-account-primary');
  assert.ok(requests.some(request => request.surface === 'phone' && request.command.action === 'reorder' &&
    request.command.clientId === 'claude' && request.command.ids.join(',') === 'C,A'));
  await click(desktop, '.linger-account-refresh');
  assert.equal(await desktop.$eval('.linger-client-accounts-auto input', input => input.checked), true);
  assert.match(await desktop.$eval('.linger-account-preview', element => element.textContent), /fixture C.*fixture A/);
});

for (const [clientId, name] of clients.slice(2)) {
  for (const surface of ['desktop', 'phone']) {
    test(`${name} is enabled on ${surface} and opens its own registry`, async () => {
      await choose(fixture[surface], name);
      assert.equal(await current(fixture[surface]), `${clientId} fixture A`);
    });
  }
  test(`${name} persists the selected account across desktop and phone, and rejects failed writes`, async () => {
    await exerciseManualSwitch(clientId, name);
    for (const page of [fixture.desktop, fixture.phone]) {
      assert.equal(await visible(page, '.linger-client-accounts-auto'), false,
        'a host with manual switching only does not expose automatic switching');
    }
  });
}

test('desktop discovery adds each current account once and confirms before adding a backup', async () => {
  const discovery = await openFixture({ discoverCurrent: true });
  try {
    const { desktop, phone, states, requests } = discovery;
    const waitForNewAccount = clientId => desktop.waitForFunction(
      id => [...document.querySelectorAll('.linger-account-identity strong')].some(
        row => row.textContent === id + ' fixture D'), {}, clientId);
    await waitForNewAccount('chatgpt');
    assert.deepEqual(requests.filter(row => row.command.action === 'detectCurrent').map(row => row.clientId), ['chatgpt']);
    assert.equal(await current(desktop), 'chatgpt fixture A');
    assert.equal(await visible(phone, '.linger-account-detection'), false);
    await click(phone, '.linger-account-refresh');
    assert.equal(await phone.$eval('.linger-account-count', row => row.textContent), '4 个');
    for (const [clientId, name] of clients.slice(1)) {
      await choose(desktop, name);
      await waitForNewAccount(clientId);
      assert.equal(await current(desktop), clientId + ' fixture A');
    }
    await desktop.evaluate(() => Array.from(document.querySelectorAll('button'))
      .find(button => button.textContent.trim() === '重新检测').click());
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已登记'));
    assert.equal(requests.filter(row => row.command.action === 'registerCurrent').length, clients.length);

    const codex = states.get('chatgpt');
    codex.automatic = true;
    codex.accounts.pop();
    delete codex.desktopAccount;
    codex.revision++;
    await choose(desktop, 'ChatGPT');
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection button').textContent === '添加并加入备用顺序');
    assert.equal(codex.accounts.length, 3);
    await click(desktop, '.linger-account-detection button');
    await waitForNewAccount('chatgpt');
    assert.equal(requests.findLast(row => row.command.action === 'registerCurrent').command.confirmed, true);
    assert.ok(requests.filter(row => /Current$/.test(row.command.action)).every(row => row.surface === 'desktop'));

    const cursor = states.get('cursor');
    cursor.accounts.pop();
    cursor.revision++;
    let finishDetection;
    discovery.detectionDelays.set('cursor', new Promise(resolve => { finishDetection = resolve; }));
    const lateReply = desktop.waitForResponse(async response => {
      if (!response.url().includes('/accounts')) return false;
      const payload = JSON.parse(response.request().postData());
      return payload.clientId === 'cursor' && payload.action === 'detectCurrent';
    });
    try {
      await choose(desktop, 'Grok Build');
      await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('正在检测'));
      await choose(desktop, 'Kiro CLI');
    } finally {
      finishDetection();
    }
    await lateReply;
    // Wait for the late response's browser handler and the new client's marker.
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已登记'));
    assert.equal(cursor.accounts.length, 3);
    assert.equal(await current(desktop), 'kiro fixture A');
  } finally {
    await discovery.close();
  }
});


test('desktop identity refresh detects switching, deduplicates and displays protected logins', async () => {
  const f = await openFixture({ discoverCurrent: true, layoutFixture: true });
  try {
    const { desktop, phone, states, requests } = f;
    const status = () => desktop.$eval('.linger-account-detection', el => el.innerText);
    const identity = () => desktop.$eval('.linger-account-current-identity', el => el.hidden ? null : el.textContent);
    const waitIdentity = label => desktop.waitForFunction(text =>
      !document.querySelector('.linger-account-current-identity').hidden &&
      document.querySelector('.linger-account-current-identity').textContent.includes(text), {}, label);
    const refresh = () => desktop.evaluate(() => [...document.querySelectorAll('button')]
      .find(button => button.textContent.trim() === '刷新账号').click());
    const count = clientId => requests.filter(r => r.clientId === clientId && r.command.action === 'registerCurrent').length;

    await waitIdentity('chatgpt fixture D');
    assert.equal(count('chatgpt'), 1);
    const grok = states.get('grok');
    grok.fixtureCurrentId = 'A'; // Already registered by hand.
    await choose(desktop, 'Grok CLI');
    await waitIdentity('grok fixture A');
    assert.equal(count('grok'), 0);
    grok.fixtureCurrentId = 'E';
    // Advance only the test's browser clock so the ordinary list timer
    // performs a periodic recheck without any click or real provider.
    await desktop.bringToFront();
    await desktop.evaluate(() => { const real = Date.now; Date.now = () => real() + 130000; });
    await desktop.waitForFunction(() => document.querySelector('.linger-account-current-identity')
      .textContent.includes('grok fixture E'), {timeout: 16000});
    assert.equal(count('grok'), 1);
    assert.equal(grok.activeId, 'A', 'recognition does not switch the default');
    await refresh();
    await waitIdentity('grok fixture E');
    assert.equal(count('grok'), 1, 'repeat detection never duplicates a registered identity');

    f.foreign.add('grok');
    await refresh();
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').innerText.includes('连接不可用'));
    assert.equal(await identity(), null, 'a failed list cannot retain the last verified identity as current');
    f.foreign.delete('grok');
    await refresh();
    await waitIdentity('grok fixture E');
    assert.equal(count('grok'), 1);

    grok.fixtureCurrentId = 'F';
    grok.fixtureDetectionStatus = 'observedOnly';
    await refresh();
    await waitIdentity('grok fixture F');
    assert.match(await status(), /仅显示当前登录/);
    assert.equal(count('grok'), 1);
    assert.equal(grok.accounts.some(row => row.id === 'F'), false);
    grok.fixtureDetectionStatus = 'ignored';
    await refresh();
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').innerText.includes('此前已移除'));
    assert.equal(await identity(), '当前登录：grok fixture F');
    assert.equal(count('grok'), 1, 'deleted identity is visible but never restored');
    grok.fixtureDetectionStatus = 'unavailable';
    await refresh();
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').innerText.includes('尚未核验本机账号'));
    assert.equal(await identity(), null);
    assert.equal(await desktop.evaluate(() => [...document.querySelectorAll('.linger-account-priority')].some(e => e.textContent === '当前登录')), false);
    assert.equal(count('grok'), 1);

    const cursor = states.get('cursor');
    cursor.fixtureDetectionStatus = 'unavailable';
    await choose(desktop, 'Grok Build');
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').innerText.includes('尚未核验本机账号'));
    assert.equal(await identity(), null);
    assert.equal(count('cursor'), 0);
    assert.equal(await visible(phone, '.linger-account-current-identity'), false, 'no desktop identity probe from phone');
  } finally {
    await f.close();
  }
});

test('desktop discovery retries once after a concurrent edit and clears a failed login badge', async () => {
  const fixture = await openFixture({ discoverCurrent: true });
  try {
    const { desktop, states, requests, detectionDelays } = fixture;
    const cursor = states.get('cursor');
    let release;
    detectionDelays.set('cursor', new Promise(resolve => { release = resolve; }));
    try {
      await choose(desktop, 'Grok Build');
      await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('正在检测'));
      cursor.revision++;
    } finally {
      detectionDelays.delete('cursor');
      release();
    }
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已添加'));
    const probeRequests = () => requests.filter(r => r.clientId === 'cursor' && r.command.action === 'detectCurrent');
    assert.deepEqual(probeRequests().map(r => r.command.revision), [1, 2]);
    assert.equal(requests.filter(r => r.clientId === 'cursor' && r.command.action === 'registerCurrent').length, 1);
    const hasBadge = () => desktop.evaluate(() => [...document.querySelectorAll('.linger-account-priority')]
      .some(span => span.textContent === '当前登录'));
    assert.equal(await hasBadge(), true);
    cursor.fixtureDetectionError = '无法核验当前登录';
    await desktop.evaluate(() => [...document.querySelectorAll('button')]
      .find(button => button.textContent.trim() === '重新检测').click());
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('无法核验当前登录'));
    assert.equal(await hasBadge(), false);
    assert.equal(probeRequests().length, 3, 'ordinary failures are not retried');
  } finally {
    await fixture.close();
  }
});

test('unified Grok native login is visible for both CLI and Build without creating routing accounts', async () => {
  const fixture = await openFixture({ discoverCurrent: true, nativeQuotaFixture: true });
  try {
    const { desktop, states, requests } = fixture;
    const label = 'native@example.invalid';
    const quota = { status: 'observed', checkedAt: Date.now(),
      windows: [{ label: '共享周额度', remainingPercent: 71.5, durationSeconds: 604800,
        resetsAt: Math.floor(Date.now()/1000)+3600 }],
      note: 'Grok Build 与 Grok CLI 共用首方模型周额度；只读展示，不参与账号切换。' };
    const quotaText = () => desktop.$eval('.linger-account-current-quota', el => el.hidden ? '' : el.innerText);
    const waitQuota = text => desktop.waitForFunction(text => {
      const panel = document.querySelector('.linger-account-current-quota');
      return panel && !panel.hidden && panel.innerText.includes(text);
    }, {}, text);
    for (const client of ['grok', 'cursor']) {
      const state = states.get(client);
      state.fixtureDetectionStatus = 'observedOnly';
      state.fixtureCurrentLabel = label;
      state.fixtureDetectionMessage = client === 'grok' ? 'ACP 未返回完整账号身份' : '与 Grok CLI 共用原生登录';
      state.fixtureCurrentQuota = quota;
    }
    for (const [client, name] of [['grok', 'Grok CLI'], ['cursor', 'Grok Build']]) {
      await choose(desktop, name);
      await desktop.waitForFunction(text => {
        const badge = document.querySelector('.linger-account-current-identity');
        return !badge.hidden && badge.textContent === '当前登录：' + text;
      }, {}, label);
      await waitQuota('71.5%');
      assert.match(await quotaText(), /共享周额度/);
      assert.match(await quotaText(), /只读展示，不参与账号切换/);
      assert.doesNotMatch(await quotaText(), /5 小时/);
      assert.equal(await desktop.$eval('.linger-account-current-quota [role="meter"]', meter => meter.getAttribute('aria-valuenow')), '71.5');
      assert.equal(await desktop.$eval('.linger-account-current-quota', el => el.querySelectorAll('[data-quota-account-id]').length), 0);
      assert.match(await desktop.$eval('.linger-account-detection', el => el.innerText), /保持不变/);
      assert.equal(states.get(client).accounts.length, 3);
      assert.equal(states.get(client).activeId, 'A');
      assert.equal(requests.filter(row => row.clientId === client && row.command.action === 'registerCurrent').length, 0);
    }
    states.get('cursor').fixtureCurrentQuota = { status: 'unavailable', checkedAt: Date.now(), reason: '原生 Usage 未完整返回额度' };
    await click(desktop, '.linger-account-current-quota [data-current-quota-refresh]');
    await waitQuota('原生 Usage 未完整返回额度');
    assert.equal(requests.findLast(row => row.surface === 'desktop' && row.clientId === 'cursor' &&
      row.command.action !== 'list').command.action, 'readCurrentQuota');
    assert.doesNotMatch(await quotaText(), /71.5%/);
    assert.equal(await desktop.$eval('.linger-account-current-quota', el => el.querySelectorAll('[role="meter"]').length), 0);
    states.get('cursor').fixtureCurrentLabel = 'new@example.invalid';
    states.get('cursor').fixtureCurrentQuota = { ...quota, windows: [{ ...quota.windows[0], remainingPercent: 42 }] };
    await click(desktop, '.linger-account-current-quota [data-current-quota-refresh]');
    await waitQuota('42%');
    assert.doesNotMatch(await quotaText(), /71.5%/);
    assert.equal(await desktop.$eval('.linger-account-current-identity', el => el.textContent), '当前登录：new@example.invalid');
    states.get('cursor').fixtureDetectionStatus = 'unavailable';
    await desktop.evaluate(() => [...document.querySelectorAll('button')].find(button => button.textContent.trim() === '刷新账号').click());
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').innerText.includes('尚未核验本机账号'));
    assert.equal(await desktop.$eval('.linger-account-current-identity', el => el.hidden), true);
    assert.equal(await desktop.$eval('.linger-account-current-quota', el => el.hidden), true);
  } finally {
    await fixture.close();
  }
});

test('paired phone reads shared Grok quota without desktop registration and clears changed or revoked data', async () => {
  const fixture = await openFixture({ nativeQuotaFixture: true, providerQuotaFixture: true });
  try {
    const { phone, states, requests, detectionDelays } = fixture;
    const label = 'native@example.invalid';
    const makeQuota = (remainingPercent) => ({
      status: 'observed', checkedAt: Date.now(),
      windows: [{ label: '共享周额度', remainingPercent, durationSeconds: 604800,
        resetsAt: Math.floor(Date.now()/1000)+3600 }],
      note: 'Grok Build 与 Grok CLI 共用首方模型周额度；只读展示，不参与账号切换。',
    });
    const waitText = text => phone.waitForFunction(text =>
      document.querySelector('.linger-account-detection').innerText.includes(text), {}, text);
    const meter = () => phone.$eval('.linger-account-current-quota', el =>
      el.querySelector('[role="meter"]')?.getAttribute('aria-valuenow') || null);
    const refresh = () => click(phone, '.linger-account-current-quota [data-current-quota-refresh]');
    for (const [client, name] of [['grok', 'Grok CLI'], ['cursor', 'Grok Build']]) {
      const provider = states.get(client);
      provider.fixtureCurrentLabel = label;
      provider.fixtureCurrentQuota = makeQuota(71.5);
      await choose(phone, name);
      await waitText('71.5%');
      assert.equal(await meter(), '71.5');
      assert.match(await phone.$eval('.linger-account-current-quota', el => el.innerText), /共享周额度/);
      assert.equal(await phone.$eval('.linger-account-current-quota', el => el.querySelectorAll('[data-quota-account-id]').length), 0);
      const request = requests.findLast(row => row.surface === 'phone' && row.clientId === client && row.command.action === 'readCurrentQuota');
      assert.deepEqual(Object.keys(request.command).sort(), ['action','clientId','revision']);
      assert.equal(provider.accounts.length, 3);
      assert.equal(provider.activeId, 'A');
    }
    const build = states.get('cursor');
    let release;
    detectionDelays.set('cursor', new Promise(resolve => { release = resolve; }));
    await refresh();
    await waitText('上次核验登录：');
    assert.equal(await meter(), '71.5', 'only the current selector’s recent result remains during refresh');
    assert.match(await phone.$eval('.linger-account-current-quota', el => el.innerText), /历史数据/);
    build.fixtureCurrentLabel = 'new@example.invalid';
    build.fixtureCurrentQuota = makeQuota(42);
    detectionDelays.delete('cursor');
    release();
    await waitText('42%');
    assert.equal(await meter(), '42');
    assert.match(await phone.$eval('.linger-account-current-identity', el => el.innerText), /new@example.invalid/);
    build.fixtureCurrentQuota = {status:'unavailable', checkedAt:Date.now(), reason:'原生 Usage 未完整返回额度'};
    await refresh();
    await waitText('原生 Usage 未完整返回额度');
    assert.equal(await meter(), null);
    build.fixtureCurrentQuota = makeQuota(64);
    build.fixtureCurrentClientId = 'grok';
    await refresh();
    await waitText('电脑未返回对应客户端');
    assert.equal(await meter(), null);
    delete build.fixtureCurrentClientId;
    await click(phone, '.linger-account-list-actions .linger-account-refresh:last-child');
    await waitText('64%');
    build.fixtureDetectionError = '手机账号或配对已变化';
    await refresh();
    await waitText('手机账号或配对已变化');
    assert.equal(await meter(), null);
    delete build.fixtureDetectionError;
    build.fixtureDetectionStatus = 'unavailable';
    await click(phone, '.linger-account-list-actions .linger-account-refresh:last-child');
    await waitText('尚未核验本机账号');
    assert.equal(await meter(), null);
    assert.equal(await phone.$eval('.linger-account-current-identity', el => el.hidden), true);
    await choose(phone, 'Claude Code');
    assert.equal(await visible(phone, '.linger-account-detection'), false);
    assert.equal(requests.filter(row => row.surface === 'phone' && ['detectCurrent','registerCurrent'].includes(row.command.action)).length, 0);
    assert.equal(requests.filter(row => row.surface === 'phone' && ['grok','cursor'].includes(row.clientId) &&
      row.command.action === 'refreshQuota').length, 0, 'no unsupported registered-account refresh can block current native quota');
  } finally {
    await fixture.close();
  }
});

test('selecting the Grok Bot account refreshes the native login marker', async () => {
  const discovery = await openFixture({ discoverCurrent: true });
  try {
    const { desktop } = discovery;
    await choose(desktop, 'Grok Bot');
    const loggedIn = () => desktop.evaluate(() => [...document.querySelectorAll('.linger-account-identity')]
      .find(row => [...row.querySelectorAll('span')].some(label => label.textContent === '当前登录'))
      ?.querySelector('strong').textContent ?? null);
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已添加'));
    assert.equal(await loggedIn(), 'grok-bot fixture D');
    await click(desktop, '[data-account-id=B]');
    assert.equal(await current(desktop), 'grok-bot fixture B');
    assert.equal(await loggedIn(), 'grok-bot fixture B');

    discovery.reject.add('grok-bot');
    await click(desktop, '[data-account-id=C]');
    discovery.reject.delete('grok-bot');
    assert.equal(await current(desktop), 'grok-bot fixture B');
    assert.equal(await loggedIn(), null, 'a failed switch does not prove the native login stayed unchanged');

    // Restore a verified marker before simulating a switch from the phone.
    await desktop.evaluate(() => [...document.querySelectorAll('button')]
      .find(button => button.textContent.trim() === '重新检测').click());
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已登记'));
    assert.equal(await loggedIn(), 'grok-bot fixture D');

    await choose(discovery.phone, 'Grok Bot');
    await click(discovery.phone, '[data-account-id=C]');
    discovery.states.get('grok-bot').fixtureCurrentId = 'C';
    await click(desktop, '.linger-account-refresh');
    assert.equal(await current(desktop), 'grok-bot fixture C');
    await desktop.waitForFunction(() => document.querySelector('.linger-account-current-identity').textContent.includes('grok-bot fixture C'));
    assert.equal(await loggedIn(), 'grok-bot fixture C', 'manual refresh verifies native identity separately');

    await choose(desktop, 'Claude Code');
    await desktop.waitForFunction(() => document.querySelector('.linger-account-detection').textContent.includes('已添加'));
    assert.equal(await loggedIn(), 'claude fixture D');
    await click(desktop, '[data-account-id=B]');
    assert.equal(await current(desktop), 'claude fixture B');
    assert.equal(await loggedIn(), 'claude fixture D', 'other clients keep their independently detected native login');
  } finally {
    await discovery.close();
  }
});

// Exercise the real account picker and rows inside a scrollable drawer/sheet.
test('narrow account rows retain readable identity and stable keyboard focus', async t => {
  const layout = await openFixture({ layoutFixture: true });
  try {
    const { desktop, phone, states } = layout;
    const trigger = '.linger-account-picker-trigger';
    const longName = 'a'.repeat(100) + '@example.invalid';
    await t.test('desktop drawer scroll dismisses the focused picker', async () => {
      await desktop.bringToFront();
      await desktop.focus(trigger);
      await desktop.keyboard.press('ArrowDown');
      assert.equal(await desktop.$eval(trigger, node => node.ariaExpanded), 'true');
      assert.equal(await desktop.evaluate(() => document.activeElement.getAttribute('role')), 'menuitemradio');
      await desktop.$eval('.fixture-account-scroll', node => { node.scrollTop += 30; });
      await desktop.waitForFunction(selector => document.querySelector(selector).ariaExpanded === 'false', { timeout: 1400 }, trigger);
      assert.equal(await desktop.evaluate(selector => document.activeElement.matches(selector), trigger), true);
    });
    // Cleanup independently of the preceding assertion to exercise each defect.
    await desktop.keyboard.press('Escape');
    await t.test('long desktop accounts do not collapse into a thin vertical column', async () => {
      const chatgpt = states.get('chatgpt');
      chatgpt.accounts[1].label = longName;
      chatgpt.revision++;
      await desktop.waitForFunction(label => [...document.querySelectorAll('.linger-account-identity strong')]
        .some(node => node.textContent === label), {}, longName);
      const width = await desktop.evaluate(label => {
        const strong = [...document.querySelectorAll('.linger-account-identity strong')].find(node => node.textContent === label);
        return Math.round(strong.parentElement.getBoundingClientRect().width);
      }, longName);
      assert.ok(width >= 110, 'identity column only ' + width + 'px wide');
      await phone.setViewport({ width: 320, height: 680, isMobile: true, hasTouch: true });
      await phone.bringToFront();
      await phone.waitForFunction(label => [...document.querySelectorAll('.linger-account-identity strong')]
        .some(node => node.textContent === label), {}, longName);
      assert.equal(await phone.$eval('.fixture-account-scroll', el => el.scrollWidth > el.clientWidth), false);
      await phone.focus(trigger);
      await phone.keyboard.press('ArrowDown');
      await phone.keyboard.press('End');
      assert.match(await phone.evaluate(() => document.activeElement.textContent), /Grok Bot/);
      await phone.keyboard.press('Escape');
      assert.equal(await phone.evaluate(selector => document.activeElement.matches(selector), trigger), true);
    });
    await t.test('background updates preserve keyboard focus on the same remove action', async () => {
      await desktop.bringToFront();
      const selector = '.linger-account-remove';
      await desktop.focus(selector);
      const original = await desktop.$eval(selector, node => node.getAttribute('aria-label'));
      const chatgpt = states.get('chatgpt');
      chatgpt.note = '同一账号列表状态更新';
      chatgpt.revision++;
      await desktop.waitForFunction(() => document.querySelector('[role=status]').textContent === '同一账号列表状态更新');
      const currentLabel = await desktop.evaluate(() => document.activeElement.getAttribute('aria-label'));
      assert.equal(currentLabel, original);

      // Background updates also preserve an open inline confirm panel and focus.
      await desktop.click('[data-remove-account-id=B]');
      await desktop.keyboard.press('Tab');
      assert.equal(await desktop.evaluate(() => document.activeElement.dataset.confirmRemoveId), 'B');
      chatgpt.note = '确认删除期间后台状态更新';
      chatgpt.revision++;
      await desktop.waitForFunction(() => document.querySelector('[role=status]').textContent === '确认删除期间后台状态更新');
      assert.equal(await visible(desktop, '.linger-account-remove-confirm-box'), true);
      assert.equal(await desktop.evaluate(() => document.activeElement.dataset.confirmRemoveId), 'B');
      await desktop.keyboard.press('Escape');
    });
  } finally {
    await layout.close();
  }
});

test('desktop and paired phone delete accounts with confirmation, including default and last accounts', async () => {
  const deletion = await openFixture();
  try {
    const { desktop, phone, states, requests, bound } = deletion;
    await choose(desktop, 'ChatGPT');
    await choose(phone, 'ChatGPT');

    // Open inline confirm on B, verify safe focus on cancel, dismiss with Escape.
    await click(desktop, '[data-remove-account-id=B]');
    assert.equal(await desktop.evaluate(() => document.activeElement.dataset.cancelRemoveId), 'B');
    await desktop.keyboard.press('Escape');
    assert.equal(await visible(desktop, '.linger-account-remove-confirm-box'), false);
    assert.equal(await desktop.evaluate(() => document.activeElement.dataset.removeAccountId), 'B');

    // Bound session race without confirmUnbind is shown inline and closes the confirm box without deleting.
    bound.set('chatgpt:C', { live: 2, deleted: 1 });
    await click(desktop, '[data-remove-account-id=C]');
    await click(desktop, '[data-confirm-remove-id=C]');
    assert.match(await feedback(desktop), /绑定/);
    assert.match(await desktop.$eval('[data-remove-error-id=C]', el => el.textContent), /绑定/);
    assert.equal(await visible(desktop, '.linger-account-remove-confirm-box'), false);
    assert.equal(states.get('chatgpt').accounts.length, 3);

    // Refresh loads bound counts, confirm box warns and offers unbind-and-delete, and running blocks deletion.
    states.get('chatgpt').accounts.find(a => a.id === 'C').boundSessions = { live: 2, deleted: 1 };
    bound.set('chatgpt:C', { live: 2, deleted: 1, running: true });
    await click(desktop, '.linger-account-refresh');
    await click(desktop, '[data-remove-account-id=C]');
    assert.match(await desktop.$eval('.linger-account-remove-copy', el => el.textContent), /2 个活跃会话、1 个回收站会话/);
    assert.equal(await desktop.$eval('[data-confirm-remove-id=C]', el => el.textContent), '解绑并删除');
    await click(desktop, '[data-confirm-remove-id=C]');
    assert.match(await desktop.$eval('[data-remove-error-id=C]', el => el.textContent), /正在执行/);
    assert.equal(states.get('chatgpt').accounts.length, 3);

    // Once idle, clicking 解绑并删除 sends confirmUnbind + expected counts and deletes C.
    bound.set('chatgpt:C', { live: 2, deleted: 1, running: false });
    await click(desktop, '[data-remove-account-id=C]');
    await click(desktop, '[data-confirm-remove-id=C]');
    const unbindRequest = requests.findLast(r => r.command.action === 'remove');
    assert.equal(unbindRequest.command.confirmUnbind, true);
    assert.equal(unbindRequest.command.expectedLive, 2);
    assert.equal(unbindRequest.command.expectedDeleted, 1);
    assert.equal(states.get('chatgpt').accounts.length, 2);
    assert.match(await feedback(desktop), /2 个活跃会话、1 个回收站会话/);
    // Restore C so the rest of the scenario tests non-default, default, and last deletion.
    states.get('chatgpt').accounts.push({ id: 'C', label: 'chatgpt C', boundSessions: { live: 0, deleted: 0 } });
    states.get('chatgpt').revision++;
    await click(desktop, '.linger-account-refresh');

    // Manual refresh keeps an open confirmation panel intact.
    await click(desktop, '[data-remove-account-id=B]');
    states.get('chatgpt').note = '手动刷新后状态更新';
    states.get('chatgpt').revision++;
    await click(desktop, '.linger-account-refresh');
    assert.equal(await visible(desktop, '.linger-account-remove-confirm-box'), true);

    // Confirm deleting non-default B on desktop.
    await click(desktop, '[data-confirm-remove-id=B]');
    assert.equal(states.get('chatgpt').accounts.length, 2);
    assert.equal(requests.findLast(r => r.command.action === 'remove').surface, 'desktop');

    // Enable automatic switching, then delete the active account A from the paired phone.
    await click(phone, '.linger-account-refresh');
    await click(phone, '.linger-account-auto-copy');
    assert.equal(states.get('chatgpt').automatic, true);
    await click(phone, '[data-remove-account-id=A]');
    const copy = await phone.$eval('.linger-account-remove-copy', el => el.textContent);
    assert.match(copy, /清空默认选择/);
    assert.match(copy, /自动切换将关闭/);
    await click(phone, '[data-confirm-remove-id=A]');
    const afterActive = states.get('chatgpt');
    assert.equal(requests.findLast(r => r.command.action === 'remove').surface, 'phone');
    assert.equal(afterActive.activeId, null);
    assert.equal(afterActive.automatic, false);
    assert.deepEqual(afterActive.accounts.map(a => a.id), ['C']);

    // Delete the last remaining account on paired phone and verify empty state.
    await click(phone, '[data-remove-account-id=C]');
    await click(phone, '[data-confirm-remove-id=C]');
    assert.equal(states.get('chatgpt').accounts.length, 0);
    assert.match(await phone.$eval('.linger-account-empty', el => el.textContent), /请在电脑端登录对应客户端/);
  } finally {
    await deletion.close();
  }
});

test('manual silent default selection clearly distinguishes desktop login on both surfaces', async () => {
  const f = await openFixture();
  try {
    const { desktop, phone, states, requests } = f;
    const state = states.get('chatgpt');
    state.desktopAccount = { id: 'A', label: 'chatgpt fixture A' };
    await click(desktop, '.linger-account-refresh');
    assert.equal(await visible(desktop, '.linger-account-desktop-status'), false);
    await click(desktop, '[data-account-id=B]');
    assert.equal(state.activeId, 'B');
    assert.equal(state.desktopAccount.id, 'A');
    for (const page of [desktop, phone]) {
      await click(page, '.linger-account-refresh');
      assert.equal(await current(page), 'chatgpt fixture B');
      assert.equal(await page.$eval('[data-desktop-current] strong', n => n.textContent), 'chatgpt fixture A');
      assert.match(await page.$eval('.linger-account-desktop-status', n => n.textContent),
        /新静默会话默认：chatgpt fixture B；桌面登录仍为：chatgpt fixture A/);
      assert.equal(await page.$eval('[data-current] .is-current', n => n.textContent), '新静默默认');
      assert.ok(await page.$('[data-current] .is-current svg'));
    }
    await phone.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
    assert.equal(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await click(phone, '[data-account-id=A]');
    assert.equal(state.activeId, 'A');
    assert.equal(await visible(phone, '.linger-account-desktop-status'), false);
    assert.equal(requests.filter(r => r.command.action === 'select').length, 2);
    assert.ok(requests.every(r => ['list', 'loginStatus', 'select'].includes(r.command.action)));
  } finally {
    await f.close();
  }
});

test('explicit manual desktop alignment verifies identity and keeps default on mismatches', async () => {
  const f = await openFixture();
  try {
    const { desktop, phone, states, requests } = f;
    const state = states.get('chatgpt');
    state.assistedAlignment = true;
    state.silentDefaultId = 'A';
    state.desktopAccount = { id: 'A', label: 'chatgpt fixture A' };
    for (const page of [desktop, phone]) {
      await click(page, '.linger-account-refresh');
      const before = requests.filter(r => r.command.action === 'alignDesktop').length;
      await click(page, '[data-align-account-id=B]');
      assert.equal(requests.filter(r => r.command.action === 'alignDesktop').length, before);
      assert.equal(await visible(page, '[data-align-confirm=B]'), true);
      const revision = state.revision;
      await click(page, '[data-align-confirm=B]');
      assert.equal(state.silentDefaultId, 'A');
      assert.equal(state.revision, revision);
      assert.equal(await visible(page, '[data-align-confirm=B]'), true);
      state.desktopAccount = { id: 'B', label: 'chatgpt fixture B' };
      await click(page, '[data-align-confirm=B]');
      assert.equal(state.silentDefaultId, 'B');
      assert.equal(state.activeId, 'B');
      assert.equal(await visible(page, '[data-align-confirm=B]'), false);
      state.desktopAccount = { id: 'A', label: 'chatgpt fixture A' };
      state.silentDefaultId = 'A';
      state.activeId = 'A';
      state.revision++;
    }
    await click(phone, '.linger-account-refresh');
    await click(phone, '[data-align-account-id=B]');
    state.revision++;
    await click(phone, '.linger-account-refresh');
    assert.equal(await visible(phone, '[data-align-confirm=B]'), false);
    await click(phone, '[data-align-account-id=B]');
    await click(phone, '[data-align-only=B]');
    assert.equal(state.silentDefaultId, 'B');
    assert.equal(state.desktopAccount.id, 'A');
    // A concurrent desktop identity change after save is partial, never verified.
    await click(phone, '[data-align-account-id=B]');
    state.desktopAccount = { id: 'B', label: 'chatgpt fixture B' };
    state.fixtureAlignmentLost = true;
    await click(phone, '[data-align-confirm=B]');
    assert.equal(state.silentDefaultId, 'B');
    assert.equal(state.desktopAccount, null);
    assert.match(await feedback(phone), /无法确认两者一致/);
    assert.equal(await phone.$eval('.linger-account-feedback', n => n.dataset.tone), 'warning');
    await phone.setViewport({ width: 320, height: 568, isMobile: true, hasTouch: true });
    assert.equal(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  } finally {
    await f.close();
  }
});
