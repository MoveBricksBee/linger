'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { mkdtempSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { before, test } = require('node:test');
const { readArtifact } = require('./native-artifact.cjs');

const providers = [
  ['grok', 'grok_cli'], ['kiro', 'kiro_cli'], ['cursor', 'cursor'],
  ['antigravity', 'antigravity'], ['grok-bot', 'grok_bot'],
];
let binary;
let routes;

function run(command, args, env = process.env, timeout = 15000) {
  const result = spawnSync(command, args, { env, encoding: 'utf8', timeout, windowsHide: true });
  if (result.error) throw result.error;
  return result;
}

function rustFixture(name, result) {
  assert.equal(result.status, 0, `${name}\n${result.stdout}\n${result.stderr}`);
  assert.ok(result.stdout.split(/\r?\n/).some(line => line.startsWith('test ') &&
    (line.endsWith(`::${name} ... ok`) || line === `test ${name} ... ok`)), `${name} actually executed`);
  assert.match(result.stdout, /test result: ok\. 1 passed; 0 failed/);
}

before(() => {
  const artifact = readArtifact();
  binary = artifact.binary;
  const directory = mkdtempSync(join(tmpdir(), 'linger-account-probe-'));
  try {
    const result = run(binary, ['mobile::managed_account_acceptance::inspect_account_routes', '--exact', '--nocapture'], {
      ...process.env, LINGER_ACCOUNT_PROBE_ROOT: directory,
    });
    if (result.status !== 0 || !/1 passed; 0 failed/.test(result.stdout)) {
      throw new Error(`The native account route probe could not run:\n${result.stdout}\n${result.stderr}`);
    }
    const prefix = 'LINGER_ACCOUNT_ROUTE_PROBE=';
    const response = result.stdout.split(/\r?\n/).find(line => line.startsWith(prefix));
    if (!response) throw new Error('The native account route probe emitted no route results');
    routes = JSON.parse(response.slice(prefix.length));
    if (!artifact.exact && providers.every(([id]) => routes[id].desktop.status === 200 && routes[id].pairedPhone.status === 200)) {
      throw new Error('Rebuild the native account artifact from the current workspace before delivery verification');
    }
  } finally {
    rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
});

function inspectBoundary(id) {
  const response = routes[id];
  assert.equal(response.unpairedPhone.status, 401, `${id} list requires pairing`);
  assert.equal(response.phoneRemoveUnpaired.status, 401, `${id} remove requires pairing`);
  for (const op of ['phoneLogin', 'phoneRegister', 'phoneSelectWithPath', 'phoneRemoveWithPath']) {
    assert.equal(response[op].status, 400, `${id} ${op} is desktop-only`);
  }
  assert.equal(response.phoneRemoveUnknown.status, 409, `${id} paired phone remove reaches registry`);
}

function inspectRegistry(id) {
  const response = routes[id];
  assert.equal(response.desktop.status, 200, `${id} desktop registry: ${response.desktop.body.error ?? ''}`);
  assert.equal(response.pairedPhone.status, 200, `${id} paired-phone registry: ${response.pairedPhone.body.error ?? ''}`);
  const before = response.desktop.body;
  if (id !== 'chatgpt') assert.equal(before.clientId, id, 'explicit provider identity in the registry');
  assert.ok(Number.isSafeInteger(before.revision));
  assert.deepEqual(before.accounts, []);
  assert.equal(before.activeId, null);
  assert.deepEqual(response.pairedPhone.body, before);
  assert.equal(response.unknownAccount.status, 409, 'unknown account IDs are rejected');
  assert.equal(response.staleRevision.status, 409, 'stale selections are rejected');
  assert.equal(response.desktopAfterRejections.status, 200);
  for (const key of ['revision', 'accounts', 'activeId']) {
    assert.deepEqual(response.desktopAfterRejections.body[key], before[key], `${id} leaves ${key} intact on rejection`);
  }
}

test('pairing and desktop-only operations are enforced for every provider ID', () => {
  for (const id of ['chatgpt', 'claude', ...providers.map(([id]) => id)]) inspectBoundary(id);
  assert.equal(routes['unknown-fixture-client'].desktop.status, 409);
  assert.equal(routes['unknown-fixture-client'].pairedPhone.status, 409);
});

test('existing Codex and Claude registries share the native desktop and paired-phone boundary', () => {
  inspectRegistry('chatgpt');
  inspectRegistry('claude');
});

test('existing Codex phone reorder persists in the desktop registry and rejects an obsolete revision', () => {
  const name = 'client_accounts_paired_phone_reorders_the_desktop_registry';
  rustFixture(name, run(binary, [`mobile::tests::${name}`, '--exact']));
});

test('existing Claude switch retains its native ACP account binding with disposable CLI identities', () => {
  const script = join(__dirname, '../claude-client-accounts-fixture.cjs');
  rustFixture('client_accounts_claude_switch_binds_native_sessions', run(process.execPath, [script, binary], process.env, 35000));
});

for (const [id, name] of providers) {
  test(`${id} exposes an isolated registry on the host and through the paired-phone route`, () => {
    inspectRegistry(id);
  });
  test(`${id} verifies the receiving process and retains old execution bindings on the managed switching path`, () => {
    inspectRegistry(id);
    const fixture = `client_accounts_managed_${name}_execution`;
    rustFixture(fixture, run(binary, [fixture]));
  });
}

test('the native Claude registry explicitly communicates whether its quota strategy is available', () => {
  assert.equal(typeof routes.claude.desktop.body.capabilities?.automatic, 'boolean',
    'Claude must expose the verified automatic-switch capability on the same registry as manual switching');
});

for (const fixture of [
  'client_accounts_managed_exhaustion_uses_verified_ordered_candidate',
  'client_accounts_managed_transient_and_auth_errors_preserve_binding',
  'client_accounts_managed_no_candidate_keeps_turn_and_default',
]) {
  test(fixture, () => rustFixture(fixture, run(binary, [fixture])));
}
