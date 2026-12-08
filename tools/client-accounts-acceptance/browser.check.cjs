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
