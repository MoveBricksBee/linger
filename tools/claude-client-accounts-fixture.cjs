'use strict';

// Drives the real registry, mobile dispatcher and ACP transport with disposable
// subscription identities. No browser sign-in, provider credentials or model requests.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { randomUUID } = require('node:crypto');
const { spawnSync } = require('node:child_process');

const testName = 'mobile::tests::client_accounts_claude_switch_binds_native_sessions';
const root = process.env.LINGER_CLAUDE_ACCOUNT_FIXTURE_ROOT;

function run() {
  assert.equal(process.argv.length, 3, 'Pass the compiled Linger unit-test executable');
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'linger-claude-client-accounts-'));
  try {
    for (const name of ['legacy', 'Account B', 'project']) fs.mkdirSync(path.join(directory, name));
    fs.writeFileSync(path.join(directory, 'Account B', 'account.json'), JSON.stringify({
      email: 'b@example.invalid', orgId: 'fixture-b', orgName: 'B'
    }));
    const env = { ...process.env, LINGER_CLAUDE_ACCOUNT_FIXTURE_ROOT: directory,
      LINGER_CLAUDE_ACP_FAKE: __filename, LINGER_CLAUDE_ACCOUNT_CLI_FIXTURE: __filename,
      CLAUDE_CODE_EXECUTABLE: process.execPath, ANTHROPIC_API_KEY: 'fixture-parent-key',
      CLAUDE_CODE_OAUTH_TOKEN: 'fixture-parent-token', CLAUDE_SECURESTORAGE_CONFIG_DIR: 'fixture-override'
    };
    delete env.CLAUDE_CONFIG_DIR;
    const test = spawnSync(path.resolve(process.argv[2]),
      [testName, '--exact', '--ignored', '--nocapture'], {
        env, encoding: 'utf8', windowsHide: true, timeout: 90000
      });
    process.stdout.write(test.stdout || '');
    process.stderr.write(test.stderr || '');
    assert.ifError(test.error);
    assert.equal(test.status, 0);
    assert.match(test.stdout, /1 passed/);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}

function launchProfile() {
  const explicit = process.env.CLAUDE_CONFIG_DIR;
  const directory = explicit || path.join(root, 'legacy');
  const relative = path.relative(fs.realpathSync(root), fs.realpathSync(directory));
  assert.ok(relative && !relative.startsWith('..') && !path.isAbsolute(relative));
  if (explicit) {
    assert.equal(process.env.ANTHROPIC_API_KEY, undefined);
    assert.equal(process.env.CLAUDE_CODE_OAUTH_TOKEN, undefined);
    assert.equal(process.env.CLAUDE_SECURESTORAGE_CONFIG_DIR, undefined);
  }
  return directory;
}

function serve() {
  if (process.argv[2] === '--version') {
    const version = path.join(root, 'cli-version');
    console.log((fs.existsSync(version) ? fs.readFileSync(version, 'utf8') : '2.1.333') + ' (Claude Code)');
    return;
  }
  const directory = launchProfile();
  const file = path.join(directory, 'account.json');
  const account = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file)) : null;
  if (process.argv[2] === 'auth') {
    if (process.argv[3] === 'login') {
      assert.deepEqual(process.argv.slice(4), ['--claudeai']);
      assert.equal(account, null);
      fs.writeFileSync(file, JSON.stringify({ email: 'a@example.invalid', orgId: 'fixture-a', orgName: 'A' }));
    } else {
      assert.deepEqual(process.argv.slice(3), ['status', '--json']);
      console.log(JSON.stringify({ loggedIn: Boolean(account), authMethod: account ? 'claude.ai' : 'none',
        apiProvider: 'firstParty', configDirectory: directory, ...account }));
      process.exitCode = account ? 0 : 1;
    }
    return;
  }

  const agentAccount = fs.existsSync(path.join(directory, 'wrong-agent-account'))
    ? { email: 'other@example.invalid', orgName: 'Other' } : account;
  const sessions = new Set();
  const held = new Map();
  const memory = id => {
    assert.match(id, /^[a-f0-9-]{36}$/);
    return path.join(directory, id + '.json');
  };
  const emit = message => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
  readline.createInterface({ input: process.stdin }).on('line', line => {
    const { id, method, params } = JSON.parse(line);
    const reply = result => emit({ id, result });
    switch (method) {
      case 'initialize':
        reply({ protocolVersion: 1, agentCapabilities: { loadSession: true, auth: { status: {} } } });
        break;
      case 'auth/status':
        reply(agentAccount ? { state: 'authenticated', accounts: [{ active: true, email: agentAccount.email,
          organization: agentAccount.orgName, _meta: { claudeCode: { kind: 'account' } } }] }
          : { state: 'unauthenticated' });
        break;
      case 'session/new': {
        const sessionId = randomUUID();
        sessions.add(sessionId);
        if (params._meta?.claudeCode?.options?.persistSession !== false) fs.writeFileSync(memory(sessionId), params.cwd);
        reply({ sessionId });
        break;
      }
      case 'session/load':
        assert.equal(fs.readFileSync(memory(params.sessionId), 'utf8'), params.cwd);
        sessions.add(params.sessionId);
        reply({});
        break;
      case 'session/close':
        assert.ok(sessions.delete(params.sessionId));
        reply({});
        break;
      case 'session/prompt':
        assert.ok(sessions.has(params.sessionId));
        if (params.prompt[0].text === 'hold-for-stop') {
          held.set(params.sessionId, id);
          fs.writeFileSync(path.join(root, 'held-' + params.sessionId), '');
          break;
        }
        emit({ method: 'session/update', params: { sessionId: params.sessionId, update: {
          sessionUpdate: 'agent_message_chunk', content: { type: 'text',
            text: 'reply from ' + (agentAccount?.orgName || 'legacy') + ': ' + params.prompt[0].text }
        } } });
        reply({ stopReason: 'end_turn' });
        break;
      case 'session/cancel':
        assert.ok(sessions.has(params.sessionId));
        if (held.has(params.sessionId)) {
          emit({ id: held.get(params.sessionId), result: { stopReason: 'cancelled' } });
          held.delete(params.sessionId);
        }
        break;
      default:
        emit({ id, error: { code: -32601, message: 'unsupported fixture method' } });
    }
  }).on('close', () => process.exit(0));
}

if (root) serve();
else run();
