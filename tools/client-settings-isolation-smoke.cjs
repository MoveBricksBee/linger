// Exercise shipped settings code without live clients, prompts, or user storage.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');

const root = path.resolve(__dirname, '..');
const compose = fs.readFileSync(path.join(root, 'frontend/assets/linger-compose.js'), 'utf8');
const app = fs.readFileSync(path.join(root, 'frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');

function extractFunction(name, appSource = app) {
  const app = appSource;
  let start = app.indexOf('function ' + name + '(');
  assert.ok(start >= 0, 'Missing shipped function: ' + name);
  if (app.slice(start - 6, start) === 'async ') start -= 6;
  const open = app.indexOf('{', start);
  let depth = 0;
  for (let index = open; index < app.length; index++) {
    if (app[index] === '{') depth++;
    if (app[index] === '}' && --depth === 0) return app.slice(start, index + 1);
  }
  throw new Error('Unclosed shipped function: ' + name);
}

test('new-session preferences round-trip independently for every supported composer', () => {
  const values = new Map();
  const context = {
    window: {},
    localStorage: {
      getItem: key => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
      removeItem: key => values.delete(key),
    },
  };
  const instrumented = compose.replace(/\}\)\(\);\s*$/, 'window.__settingsTest = {state, saveLast, loadLast};\n})();');
  assert.notEqual(instrumented, compose, 'Composer test hook must be attached');
  vm.runInNewContext(instrumented, context);
  const { state, saveLast, loadLast } = context.window.__settingsTest;
  const engines = ['cursor', 'grok', 'chatgpt', 'claude', 'kiro', 'antigravity'];
  for (const engine of engines) {
    Object.assign(state, {
      engine,
      model: engine + '-model',
      effort: 'high',
      mode: engine === 'cursor' ? 'agent' : 'default',
      params: {},
      models: [{ name: engine + '-model', label: engine, efforts: [{ id: 'high', label: 'High' }] }],
    });
    saveLast();
  }
  for (const engine of engines) {
    state.engine = engine;
    assert.equal(loadLast().model, engine + '-model', engine + ' must reload its own last model');
  }
  assert.equal(JSON.parse(values.get('linger.desktop.grokModel.v1')).model, 'grok-model',
    'Opening another client must not overwrite the Grok quick-create preference');
});

function modeContext(engine) {
  const is = value => session => session?.platform === value;
  return {
    lingerActiveSession: { value: { id: engine + '-fixture', platform: engine, extra: {} } },
    lingerActiveIsGrok: { value: engine === 'grok' },
    lingerIsChatgptClient: () => engine === 'chatgpt',
    lingerIsGrokClient: () => engine === 'grok',
    lingerIsGrokBotClient: () => engine === 'grok-bot',
    lingerIsClaudeClient: () => engine === 'claude',
    lingerIsKiroClient: () => engine === 'kiro',
    lingerIsAntigravityClient: () => engine === 'antigravity',
    lingerSessionIsChatgpt: is('chatgpt'),
    lingerSessionIsGrokBot: is('grok-bot'),
    lingerSessionIsAntigravity: is('antigravity'),
    lingerSessionIsClaude: is('claude'),
    lingerSessionIsKiro: is('kiro'),
    lingerSessionIsAcpCli: session => ['claude', 'kiro'].includes(session?.platform),
    lingerClaudeModeIds: () => engine === 'claude' ? ['catalog-mode'] : [],
  };
}

for (const engine of ['kiro', 'antigravity', 'grok-bot', 'chatgpt']) {
  test(engine + ' does not advertise unsupported Cursor session modes', () => {
    const context = modeContext(engine);
    vm.runInNewContext(extractFunction('lingerModeMenuIds'), context);
    assert.deepEqual(Array.from(context.lingerModeMenuIds()), []);
  });
}

test('Claude uses its actual mode catalog', () => {
  const context = modeContext('claude');
  vm.runInNewContext(extractFunction('lingerModeMenuIds'), context);
  assert.deepEqual(Array.from(context.lingerModeMenuIds()), ['catalog-mode']);
});

test('a delayed mode response cannot mutate a different active client', async () => {
  let resolve;
  const previous = { id: 'grok-before', platform: 'grok', preferredMode: 'default' };
  const current = { id: 'claude-after', platform: 'claude', preferredMode: 'default' };
  const context = {
    ...modeContext('grok'),
    lingerModeMenuOpen: { value: true },
    lingerModeMenuIds: () => ['plan'],
    _0x4fde18: { active_session_id: previous.id },
    lingerActiveSession: { value: previous },
    lingerShownComposerMode: () => 'default',
    lingerSetComposerMode: () => new Promise(done => { resolve = done; }),
    _0x4fa33c: () => ({ showToast() {} }),
    lingerModeCommitToken: 0,
  };
  vm.runInNewContext(extractFunction('lingerPickComposerMode'), context);
  const operation = context.lingerPickComposerMode('plan');
  assert.equal(typeof resolve, 'function', 'The original session must submit its request');
  context._0x4fde18.active_session_id = current.id;
  context.lingerActiveSession.value = current;
  resolve({ mode: 'plan' });
  await operation;
  assert.equal(current.preferredMode, 'default', 'The newly opened client must retain its mode');
  assert.equal(current.extra?.preferredMode, undefined);
});

test('Antigravity group creation imports the bridge function it calls', () => {
  const bridgeImport = app.match(/import\s*\{([^}]+)\}\s*from\s*["']\.\/tauriBridge-[^"']+["']/);
  assert.ok(bridgeImport, 'Missing Tauri command imports');
  assert.match(bridgeImport[1], /\blingerCreateAntigravitySession\b/);
});

const mobile = fs.readFileSync(path.join(root, 'src-tauri/src/mobile/web/app.js'), 'utf8');
for (const [client, source] of [['desktop', app], ['phone', mobile]]) {
  test(client + ' new session shares capabilities without another thread settings', () => {
    let saved, now = 1000;
    const context = { Date: { now: () => now }, localStorage: {
      getItem: () => saved, setItem: (_, value) => { saved = value; },
    } };
    vm.runInNewContext(extractFunction('lingerRememberChatgptCatalog', source) + '\n' +
      extractFunction('lingerSeedChatgptCatalog', source), context);
    context.lingerRememberChatgptCatalog({ engine: 'chatgpt', models: [{ id: 'a' }, { id: 'b' }],
      model: 'a', effort: 'high', serviceTier: 'priority', applied: true, modelSelectionDisabled: true });
    assert.deepEqual(Object.keys(JSON.parse(saved)).sort(), ['at', 'models']);
    const fresh = context.lingerSeedChatgptCatalog({});
    assert.equal(fresh.models.length, 2);
    assert.equal(fresh.model, ''); assert.equal(fresh.effort, '');
    assert.equal(fresh.params.length, 0); assert.equal(fresh.applied, false);
    assert.equal(fresh.modelSelectionDisabled, undefined);
    const own = context.lingerSeedChatgptCatalog({ extra: { preferredModel: 'b', preferredEffort: 'low', preferredServiceTier: 'standard' } });
    assert.equal(own.model, 'b'); assert.equal(own.effort, 'low');
    assert.equal(own.params[0].value, 'standard');
    const before = saved;
    context.lingerRememberChatgptCatalog({ engine: 'grok', models: [{ id: 'wrong' }] });
    assert.equal(saved, before, 'Other engines cannot overwrite ChatGPT capabilities');
    now += 5 * 60 * 1000;
    assert.equal(context.lingerSeedChatgptCatalog({}), null, 'Expired capabilities require a live read');
    saved = 'invalid JSON';
    assert.equal(context.lingerSeedChatgptCatalog({}), null);
    saved = JSON.stringify({ at: now, models: [null] });
    assert.equal(context.lingerSeedChatgptCatalog({}), null, 'Malformed rows cannot break the menu');
    context.localStorage.getItem = () => { throw Error('storage unavailable'); };
    assert.equal(context.lingerSeedChatgptCatalog({}), null);
  });
}
