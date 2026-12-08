'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const { join } = require('node:path');
const { randomUUID } = require('node:crypto');
const { createInterface } = require('node:readline');

const provider = process.env.LINGER_ACCOUNT_FIXTURE_PROVIDER;
assert.ok(provider === 'grok' || provider === 'kiro');
const root = process.env[provider === 'grok' ? 'GROK_HOME' : 'KIRO_HOME'];
assert.equal(fs.realpathSync(root), fs.realpathSync(process.cwd()));
assert.match(root, /linger-(grok|kiro)-account-test-/);
const identity = () => fs.readFileSync(join(root, 'account.txt'), 'utf8').trim();
const quotaOptions = () => {
  const file = join(root, 'usage.json');
  return fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {};
};
const trace = row => fs.appendFileSync(join(root, 'trace.jsonl'), JSON.stringify(row) + '\n');
const modelRows = (options, current) => ({
  currentModelId: current || options.models?.[0] || (provider === 'grok' ? 'grok-4.7' : 'kiro-test'),
  availableModels: (options.models || [provider === 'grok' ? 'grok-4.7' : 'kiro-test'])
    .map(modelId => ({ modelId, name: modelId })),
});
const conversation = id => {
  assert.match(id, /^[0-9a-f-]{36}$/);
  return join(root, id + '.json');
};
const emit = payload => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...payload }) + '\n');
createInterface({ input: process.stdin }).on('line', line => {
  const { id, method, params } = JSON.parse(line);
  const account = identity();
  const options = quotaOptions();
  const reply = result => emit({ id, result });
  const reject = (code, message, data) => emit({ id, error: { code, message, data } });
  const start = new Date(Date.now() - 6 * 86400_000);
  const reset = new Date(Date.now() + (options.expired ? -1 : 1) * 86400_000);
  switch (method) {
    case 'initialize':
      return reply({ protocolVersion: 1, agentCapabilities: { loadSession: true } });
    case '_x.ai/auth/info':
      assert.equal(provider, 'grok');
      return reply({ methodId: options.signedOut ? null : 'xai.oauth2', email: `${account}@example.invalid`, principalId: account });
    case '_x.ai/billing':
      assert.equal(provider, 'grok');
      trace({ method, account });
      if (options.unavailable) return reject(-32603, 'Quota request timeout');
      return reply({ on_demand_enabled: false, config: { isUnifiedBillingUser: true,
        creditUsagePercent: options.used ?? 20, currentPeriod: { start: start.toISOString(), end: reset.toISOString() },
        prepaidBalance: { val: options.prepaid ?? 0 } } });
    case '_x.ai/auto-topup-rule':
      return reply({ rule: { enabled: !!options.autoTopup } });
    case '_x.ai/models/list':
      return reply({ result: modelRows(options) });
    case '_kiro/account/getUsage':
      assert.equal(provider, 'kiro');
      if (options.signedOut) return reject(-32000, 'Authentication required');
      return reply({ authenticated: true, userInfo: { userId: account, email: `${account}@example.invalid` },
        nextDateReset: Math.floor(reset.getTime() / 1_000), overageConfiguration: { overageStatus: options.overage || 'DISABLED' },
        usageBreakdownList: [{ resourceType: 'CREDIT', currentUsageWithPrecision: options.used ?? 20, usageLimitWithPrecision: 100 }] });
    case 'session/new': {
      const sessionId = randomUUID();
      fs.writeFileSync(conversation(sessionId), JSON.stringify({ account, cwd: params.cwd }));
      return reply({ sessionId, models: modelRows(options) });
    }
    case 'session/load': {
      const saved = JSON.parse(fs.readFileSync(conversation(params.sessionId), 'utf8'));
      assert.deepEqual(saved, { account, cwd: params.cwd });
      trace({ method, account, id: params.sessionId });
      return reply({});
    }
    case 'session/prompt': {
      const saved = JSON.parse(fs.readFileSync(conversation(params.sessionId), 'utf8'));
      assert.equal(saved.account, account);
      trace({ method, account, id: params.sessionId });
      if (options.rejection === 'quota') return provider === 'grok'
        ? reject(-32003, 'Usage exhausted', 'subscription:free-usage-exhausted: plan quota has run out')
        : reject(-32603, 'Usage exhausted', { kind: 'monthlyLimitReached' });
      if (options.rejection === 'rate') return reject(-32003, 'Rate limited', 'Too many requests');
      if (options.rejection === 'timeout') return reject(-32603, 'Network timed out');
      if (options.rejection === 'auth') return reject(-32000, 'Authentication required');
      emit({ method: 'session/update', params: { sessionId: params.sessionId,
        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: `Reply from ${account}` } } } });
      return reply({ stopReason: 'end_turn' });
    }
    case 'session/close':
      return reply({});
    case 'session/set_config_option':
      return reply({ models: modelRows(options, params.value) });
    default:
      return emit({ id, error: { code: -32601, message: `Unsupported method ${method}` } });
  }
});
