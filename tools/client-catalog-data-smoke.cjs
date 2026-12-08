// Run with node tools/client-catalog-data-smoke.cjs. No client installations are needed.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const catalog = require('../src-tauri/src/client_catalog.json');

const products = new Map(catalog.products.map(product => [product.id, product]));
const variants = catalog.products.flatMap(product => product.variants);
const cli = variants.filter(variant => variant.kind === 'cli');
const presets = cli.flatMap(variant => variant.presets || []);

function kinds(productId) {
  return products.get(productId).variants.map(variant => variant.kind).sort();
}

function cliVariant(productId) {
  return products.get(productId).variants.find(variant => variant.kind === 'cli');
}

// Independent inventory of Orca's TuiAgent IDs at the recorded revision.
const knownAgents = [
  'aider', 'amp', 'ante', 'antigravity', 'aug', 'autohand', 'claude', 'claude-agent-teams',
  'cline', 'codebuddy', 'codebuff', 'codex', 'command-code', 'continue', 'copilot', 'crush',
  'cursor', 'devin', 'droid', 'dsh', 'freebuff', 'goose', 'grok', 'hermes', 'jcode',
  'kilo', 'kimi', 'kiro', 'mimo-code', 'mistral-vibe', 'muse', 'omp', 'openclaude',
  'openclaw', 'opencode', 'opencode2', 'pi', 'prime-agent', 'qoder', 'qoder-cn',
  'qwen-code', 'reasonix', 'rovo', 'trae', 'zcode'
];
assert.match(catalog.sourceRevision, /^[0-9a-f]{40}$/);
assert.ok(catalog.sourceUrl.includes('/' + catalog.sourceRevision + '/'));
assert.equal(products.size, catalog.products.length);
assert.equal(new Set(variants.map(variant => variant.id)).size, variants.length);
assert.deepEqual([...cli.map(variant => variant.orcaId), ...presets.map(preset => preset.id)].sort(), knownAgents);

// Display names, helper executables and aliases must never create extra home engines.
const engines = variants.map(variant => variant.engine).filter(Boolean).sort();
assert.deepEqual(engines,
  ['antigravity', 'chatgpt', 'claude', 'cursor', 'grok', 'grok-bot', 'kiro', 'kiro-ide']);
assert.deepEqual(catalog.products.filter(product => product.sessionPicker)
  .flatMap(product => product.variants.map(variant => variant.engine).filter(Boolean)).sort(), engines);

const sandbox = { window: {} };
vm.runInNewContext(fs.readFileSync(path.resolve(__dirname, '../frontend/assets/linger-session-list.js'), 'utf8'), sandbox);
const {clientGroup, clientPickerGroups} = sandbox.window.lingerSessionList;
const twoForms = [{id:'example', name:'Example', vendor:'Example', defaultKind:'desktop',
  engines:['first-cli','second-desktop'], defaultEngine:'second-desktop'}];
assert.equal(clientGroup(twoForms, 'first-cli').defaultEngine, 'second-desktop');
assert.equal(clientGroup(twoForms, 'second-desktop').id, 'example');
assert.equal(clientPickerGroups(twoForms).flatMap(group => group.items).length, 1);
assert.equal(clientPickerGroups(twoForms)[0].items[0].value, 'example');

// A new engine exposed in either shipped picker also needs an entry in the manager.
const desktopAssets = path.resolve(__dirname, '../frontend/assets');
const appShell = fs.readdirSync(desktopAssets).find(name => /^AppShell-[\w-]+\.js$/.test(name));
const pickers = [
  [path.join(desktopAssets, appShell), /function lingerLegacyClientVendorCatalog\(\) \{\s*return (\[[\s\S]*?\]);\s*\}/],
  [path.resolve(__dirname, '../src-tauri/src/mobile/web/app.js'), /const LINGER_MOBILE_CLIENT_VENDORS = (\[[\s\S]*?\n\]);/]
];
for (const [file, pattern] of pickers) {
  const literal = fs.readFileSync(file, 'utf8').match(pattern);
  assert.ok(literal, 'Unable to locate the client picker in ' + file);
  const groups = vm.runInNewContext(literal[1]);
  const enabled = [];
  for (const {items} of groups) {
    for (const item of items) {
      if (!item.disabled) enabled.push(item.value);
    }
  }
  assert.deepEqual(enabled.sort(), engines.filter(engine => engine !== 'kiro-ide'), 'Legacy picker inventory in ' + file);
}
assert.deepEqual(kinds('chatgpt'), ['cli', 'desktop']);
assert.equal(products.get('chatgpt').name, 'ChatGPT / Codex');
assert.equal(products.has('codex'), false);
assert.deepEqual(products.get('chatgpt').variants.map(v => v.id), ['chatgpt-desktop', 'codex-cli']);
assert.deepEqual(kinds('grok-bot'), ['desktop']);
assert.deepEqual(kinds('grok'), ['cli']);
for (const product of ['antigravity', 'cursor', 'kiro']) {
  assert.deepEqual(kinds(product), ['cli', 'desktop']);
}
assert.equal(cliVariant('cursor').engine, undefined);
assert.equal(cliVariant('antigravity').engine, undefined);
assert.equal(products.get('kiro').variants.find(variant => variant.kind === 'desktop').engine, 'kiro-ide');
assert.deepEqual(cliVariant('chatgpt').commands, ['codex']);
assert.equal(cliVariant('chatgpt').engine, undefined);
assert.deepEqual(cliVariant('cursor').commands, ['cursor-agent']);
assert.deepEqual(cliVariant('kiro').commands, ['kiro-cli']);
assert.deepEqual(cliVariant('dsh').commands, ['dsh-tui', 'dst']);
assert.deepEqual(cliVariant('dsh').requiredCommands, ['dsh']);
assert.deepEqual(cliVariant('qoder-cn').commands, ['qoderclicn', 'qodercn']);
assert.deepEqual(cliVariant('qoder').commands, ['qodercli', 'qoder']);
assert.deepEqual(cliVariant('kimi').commands, ['kimi', 'kimi-code']);
assert.deepEqual(cliVariant('codebuddy').commands, ['codebuddy', 'cbc']);
assert.deepEqual(cliVariant('mistral-vibe').commands, ['vibe', 'mistral-vibe']);

const commands = cli.flatMap(variant => variant.commands);
assert.equal(new Set(commands).size, commands.length);
assert.ok(!commands.includes('orca'));
assert.deepEqual(cliVariant('claude').presets.map(preset => preset.id), ['claude-agent-teams']);
assert.deepEqual(presets[0].commands, ['orca', 'orca-dev', 'orca-ide']);
assert.deepEqual(presets[0].requiredCommands, ['claude']);
assert.deepEqual(presets[0].unsupportedRuntimes, ['win32', 'wsl']);
console.log(`Client catalog OK: ${products.size} products, ${variants.length} variants, ${knownAgents.length} Orca entries.`);
