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
      await choose(desktop, 'Cursor');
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
