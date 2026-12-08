'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { execFileSync } = require('node:child_process');
const { analyze } = require('./naming-runtime.cjs');
const root = path.resolve(__dirname, '..');
const legacy = 'p' + 'chat';
function store(entries) {
  const values = new Map(entries);
  return { values, get length() { return values.size; }, key: i => [...values.keys()][i] ?? null,
    getItem: k => values.get(k) ?? null, setItem: (k, v) => values.set(k, String(v)) };
}
const localStorage = store([
  [legacy + ':debug', '1'], ['linger:debug', '0'],
  [legacy + '.launchTheme.v1', JSON.stringify({ id: 'aurora', tokens: { ['--' + legacy + '-bg']: '#123456' } })],
  [legacy + ':hook-status:last', JSON.stringify({ ['hasP' + 'ChatStamp']: true, note: legacy + ' user text' })],
  [legacy.toUpperCase() + '_FLAG', 'yes'],
  [legacy + '.chatroom.authSecret.v1', '1234567890123456789012345678901234567890123456789012345678901234'],
  [legacy + ':precise-integer', '9007199254740993'],
  [legacy + ':json-string', '  "escaped\\u0020text"  '],
  [legacy + ':json-number', ' 1 '], [legacy + ':json-boolean', ' true '], [legacy + ':json-null', ' null '],
  [legacy + ':nested-status', JSON.stringify([{ ['hasP' + 'ChatStamp']: true }])],
  ['linger:favs:C:/projects/' + legacy + '-demo', JSON.stringify(['C:/projects/' + legacy + '-demo/src/a.rs'])],
]);
const sessionStorage = store([[legacy + ':view', ' waiting ']]);
const migrate = fs.readFileSync(path.join(root, 'frontend/assets/linger-legacy-storage.js'), 'utf8');
vm.runInNewContext(migrate, { window: { localStorage, sessionStorage } });
assert.equal(localStorage.getItem('linger:debug'), '0', 'Existing current preferences win');
assert.equal(localStorage.getItem(legacy + ':debug'), '1', 'Rollback retains the old value');
assert.deepEqual(JSON.parse(localStorage.getItem('linger.launchTheme.v1')), { id: 'aurora', tokens: { '--linger-ui-bg': '#123456' } });
assert.deepEqual(JSON.parse(localStorage.getItem('linger:hook-status:last')), { hasLegacyPeerStamp: true, note: legacy + ' user text' });
assert.equal(localStorage.getItem('LINGER_FLAG'), 'yes', 'Uppercase storage names migrate');
assert.equal(sessionStorage.getItem('linger:view'), ' waiting ', 'Plain values remain byte-identical');
for (const suffix of ['.chatroom.authSecret.v1', ':precise-integer', ':json-string', ':json-number', ':json-boolean', ':json-null']) {
  assert.equal(localStorage.getItem('linger' + suffix), localStorage.getItem(legacy + suffix),
    'JSON-looking raw scalar values remain byte-identical: ' + suffix);
}
assert.match(localStorage.getItem('linger.chatroom.authSecret.v1'), /^[a-f0-9]{64}$/i,
  'A valid old chat authentication secret stays valid after migration');
assert.deepEqual(JSON.parse(localStorage.getItem('linger:nested-status')), [{ hasLegacyPeerStamp: true }],
  'Object and array diagnostic fields still migrate');
assert.equal(localStorage.getItem('linger:favs:C:/projects/linger-ui-demo'), null,
  'An existing current-namespace workspace cache must not populate another workspace');
assert.deepEqual(JSON.parse(localStorage.getItem('linger:favs:C:/projects/' + legacy + '-demo')),
  ['C:/projects/' + legacy + '-demo/src/a.rs'], 'User workspace paths and their existing favorites stay unchanged');
const first = [...localStorage.values];
vm.runInNewContext(migrate, { window: { localStorage, sessionStorage } });
assert.deepEqual([...localStorage.values], first, 'Migration is idempotent');
vm.runInNewContext(migrate, { window: { get localStorage() { throw Error('denied'); }, get sessionStorage() { throw Error('denied'); } } });
const shell = fs.readFileSync(path.join(root, 'frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
const helper = shell.slice(shell.indexOf('function lingerNormalizeImageUris('), shell.indexOf('Gc.validateLink ='));
const resolver = shell.slice(shell.indexOf('function Zc('), shell.indexOf('function Qc('));
const resolve = new Function('_0x4afccb', helper + resolver + '\nreturn Zc;')(value => 'asset:' + value);
const localPath = 'C:/photos/a b.png';
assert.equal(resolve('linger-local-image://' + encodeURIComponent(localPath)), 'asset:' + localPath, 'New image prefix uses its actual length');
assert.equal(resolve(legacy + '-local-image://' + encodeURIComponent(localPath)), 'asset:' + localPath, 'Old saved image URLs remain readable');
assert.equal(resolve('https://example.test/image.png'), 'https://example.test/image.png');
const entry = fs.readFileSync(path.join(root, 'frontend/index.html'), 'utf8');
const migrationIndex = entry.indexOf('/assets/linger-legacy-storage.js');
const applicationIndex = entry.indexOf('type="module"');
assert.ok(migrationIndex >= 0 && applicationIndex >= 0 && migrationIndex < applicationIndex,
  'Preferences migrate before the application reads its launch theme');

// Scan current source and reference assets, including the bundled string tables.
// Ignored builds, saved evidence and Git history are intentionally outside this check.
const files = new Set(execFileSync('git', ['ls-files', '--cached', '--others', '--exclude-standard', '-z'],
  { cwd: root, encoding: 'utf8', windowsHide: true }).split('\0').filter(Boolean));
const problems = [];
let textFiles = 0;
let encodedStrings = 0;
let runtimeModules = 0;
let plainModules = 0;
let serviceIds = 0;
const thirdPartyIcon = 'bxl-sna' + legacy;
const thirdPartyAssets = new Set([
  'frontend/assets/style-dvEcO-n1.css', 'frontend/assets/boxicons-Dp7W9qN3.svg',
  '.linger-reference/frontend-src/assets/style-dvEcO-n1.css',
  '.linger-reference/frontend-src/assets/boxicons-Dp7W9qN3.svg',
]);
const serviceIdAssets = new Set([
  'frontend/assets/BaseTooltip-BlQKuGEo.js', 'frontend/assets/ChatRoomPanel-DVDBxKCU.js',
  '.linger-reference/frontend-src/assets/BaseTooltip-BlQKuGEo.js',
  '.linger-reference/frontend-src/assets/ChatRoomPanel-DVDBxKCU.js',
]);
const swapCase = value => value.replace(/[a-zA-Z]/g, c =>
  c === c.toLowerCase() ? c.toUpperCase() : c.toLowerCase());
for (const file of files) {
  const absolute = path.join(root, file);
  if (!fs.existsSync(absolute) || !fs.statSync(absolute).isFile()) continue;
  if (file.toLowerCase().includes(legacy)) problems.push(file + ': old filename');
  const bytes = fs.readFileSync(absolute);
  if (bytes.includes(0)) continue;
  let source;
  try { source = new TextDecoder('utf-8', { fatal: true }).decode(bytes); } catch { continue; }
  textFiles++;
  let projectSource = source;
  if (thirdPartyAssets.has(file)) {
    assert.equal(source.split(thirdPartyIcon).length - 1, file.endsWith('.css') ? 1 : 2,
      'Third-party icon names retain their public CSS/font identifiers: ' + file);
    projectSource = source.split(thirdPartyIcon).join('third-party-icon');
  }
  if (projectSource.toLowerCase().includes(legacy)) problems.push(file + ': old source name');
  if (!/\.(?:js|cjs|mjs)$/.test(file)) continue;
  if (file.startsWith('frontend/assets/') || file.startsWith('.linger-reference/frontend-src/assets/') || file.startsWith('src-tauri/src/mobile/web/')) {
    const runtime = analyze(absolute, source);
    if (runtime.obfuscated) runtimeModules++;
    else plainModules++;
    for (const item of runtime.candidates) problems.push(`${file}:${item.line}:${item.column}: assembled old name ${item.value}`);
  }
  const unescaped = source.replace(/\\x([0-9a-f]{2})|\\u([0-9a-f]{4})/gi,
    (_, hex, unicode) => String.fromCharCode(parseInt(hex || unicode, 16)));
  if (unescaped.toLowerCase().includes(legacy)) problems.push(file + ': escaped old name');
  for (const match of source.matchAll(/(['"])([A-Za-z0-9+/=]{6,256})\1/g)) {
    for (const candidate of [match[2], swapCase(match[2])]) {
      const decoded = Buffer.from(candidate, 'base64');
      // Only inspect complete base64 tokens; Node's permissive decoder also accepts arbitrary text.
      if (decoded.toString('base64').replace(/=+$/, '') !== candidate.replace(/=+$/, '')) continue;
      encodedStrings++;
      if (decoded.toString('latin1').toLowerCase().includes(legacy)) {
        // A remote chat service owns this public_id. Renaming it would stop system-message recognition.
        if (serviceIdAssets.has(file) && decoded.toString('latin1') === legacy + 'sysa') {
          serviceIds++;
          continue;
        }
        problems.push(file + ': encoded old name at byte ' + Buffer.byteLength(source.slice(0, match.index)));
      }
    }
  }
}
assert.deepEqual(problems, [], 'Current filenames, source and encoded strings use the new naming');
assert.equal(serviceIds, serviceIdAssets.size, 'External system-message IDs retain their wire values');
console.log('Naming compatibility passed: preference priority, old values retained, theme tokens, diagnostic fields, user text, case, session storage, idempotence, restricted storage, startup order and both image URI formats.');
console.log(`Naming scan passed: ${textFiles} text files and ${encodedStrings} encoded string candidates; ${serviceIds} external service IDs retained.`);
console.log(`Runtime naming passed: ${runtimeModules} decoded modules and ${plainModules} plain modules; static concatenations checked and third-party icon names preserved.`);
