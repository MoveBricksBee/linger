'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { analyze, rewrite } = require('./naming-runtime.cjs');
const legacy = 'p' + 'chat';
const points = [...legacy].map(character => character.charCodeAt(0)).join(',');
const prefix = `(function(_0xaaaa,_0xbbbb){
function _0xcccc(_0xa,_0xb){return _0xdddd(_0xa,_0xb);}
_0xaaaa();}(_0xeeee,0));
function _0xeeee(){return ['unused'];}
function _0xdddd(_0xa,_0xb){return _0xa===0?String.fromCharCode(${points}):'other';}
`;
function run(source) {
  const context = { value: 0 };
  vm.runInNewContext(source, context, { timeout: 1000 });
  return { output: context.output, effects: context.effects || 0 };
}
let cases = 0;
function preserved(label, body, expectedEffects, mustReject = null) {
  const source = prefix + body;
  let result, rejected = false;
  try { result = analyze('purity-fixture.js', source); } catch (error) {
    assert.match(error.message, /Unsafe .* cannot be folded/, label);
    rejected = true;
  }
  if (mustReject !== null) assert.equal(rejected, mustReject, label + ' has the expected rejection policy');
  const corrected = rewrite(source, result?.candidates || []);
  assert.equal(corrected, source, label + ' preserves every expression');
  assert.deepEqual(run(corrected), run(source), label + ' preserves observable behavior');
  assert.equal(run(corrected).effects, expectedEffects, label + ' retains effects');
  cases++;
}
preserved('side-effect declaration', `
function _0xffff(_0xa,_0xb){const _0x9999=(globalThis.effects=(globalThis.effects||0)+1);return _0xdddd(_0xa,_0xb);}
globalThis.output=_0xffff(0,0);`, 1, true);
preserved('transitive side-effect wrapper', `
function _0xffff(_0xa,_0xb){const _0x9999=(globalThis.effects=(globalThis.effects||0)+1);return _0xdddd(_0xa,_0xb);}
function _0xaaaaa(_0xa,_0xb){return _0xffff(_0xa,_0xb);}
globalThis.output=_0xaaaaa(0,0);`, 1, true);
preserved('return argument side effect', `
function _0xffff(_0xa,_0xb){return _0xdddd((globalThis.effects=(globalThis.effects||0)+1,_0xa),_0xb);}
globalThis.output=_0xffff(0,0);`, 1, true);
preserved('getter installed after declaration', `
const _0x123={_0xabc:0x0};
Object.defineProperty(_0x123,'_0xabc',{get(){globalThis.effects=(globalThis.effects||0)+1;return 0;}});
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 1, true);
preserved('getter through escaped alias', `
const _0x123={_0xabc:0x0};const _0x456=_0x123;
Object.defineProperty(_0x456,'_0xabc',{get(){globalThis.effects=(globalThis.effects||0)+1;return 0;}});
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 1, true);
preserved('getter in object literal', `
const _0x123={get _0xabc(){globalThis.effects=(globalThis.effects||0)+1;return 0;},_0xdef:0x0};
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 1);
preserved('dynamic member side effect', `
const _0x123={_0xabc:0x0};
globalThis.output=_0xdddd(_0x123[(globalThis.effects=(globalThis.effects||0)+1,'_0xabc')],0);`, 1);
preserved('Object.assign mutation', `
const _0x123={_0xabc:0x0};Object.assign(_0x123,{_0xabc:1});
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 0, true);
preserved('property update', `
const _0x123={_0xabc:0x0};_0x123._0xabc++;
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 0, true);
preserved('property assignment', `
const _0x123={_0xabc:0x0};_0x123._0xabc=1;
globalThis.output=_0xdddd(_0x123._0xabc,0);`, 0, true);
preserved('read declared before object initializer', `
function _0xffff(_0xa,_0xb){return _0xdddd(_0xa,_0xb);}
function later(){return _0xffff(_0x123._0xabc,0);}
const _0x123={_0xabc:0x0};globalThis.output=later();`, 0, true);
// Dynamic arguments are intentionally left alone, without rejecting normal code.
preserved('dynamic pure-wrapper argument', `
function _0xffff(_0xa,_0xb){return _0xdddd(_0xa,_0xb);}
globalThis.output=_0xffff(globalThis.value,0);`, 0, false);
preserved('dynamic unsafe-wrapper argument', `
function _0xffff(_0xa,_0xb){const _0x9999=(globalThis.effects=(globalThis.effects||0)+1);return _0xdddd(_0xa,_0xb);}
globalThis.output=_0xffff(globalThis.value,0);`, 1, false);
const positive = prefix + `
function _0xffff(_0xa,_0xb){const _0x123={_0xabc:0x0};const _0x456=0x0;return _0xdddd(_0xa-_0x123._0xabc+_0x456,_0xb);}
function _0xaaaaa(_0xa,_0xb){return _0xffff(_0xa,_0xb);}
globalThis.output=_0xaaaaa(0,0);`;
const result = analyze('purity-fixture.js', positive);
assert.equal(result.candidates.length, 1, 'A transitive pure numeric wrapper still resolves');
assert.equal(result.candidates[0].value, legacy);
assert.equal(run(positive).output, legacy);
assert.equal(run(rewrite(positive, result.candidates)).output, 'linger');
cases++;
const projectRoot = path.resolve(__dirname, '..');
const unexpected = `${JSON.stringify('p')}+${JSON.stringify('chat-unexpected')}`;
const historicalImage = `${JSON.stringify('p')}+${JSON.stringify('chat-local-image://')}`;
const ordinary = analyze('ordinary-module.js', `export const label=${unexpected};`, { collectStrings: true });
assert.equal(ordinary.obfuscated, false);
assert.equal(ordinary.candidates.length, 1, 'Ordinary modules expose assembled legacy names');
assert.equal(ordinary.candidates[0].value, legacy + '-unexpected');
assert.ok(ordinary.strings.includes(legacy + '-unexpected'), 'Ordinary modules support collectStrings');
cases++;
const appShellFile = path.join(projectRoot, 'frontend/assets/AppShell-BD2qs8dX.js');
const compatibleShell = `function lingerNormalizeImageUris(value){return String(value).split(${historicalImage}).join('linger-local-image://');}`;
assert.equal(analyze(appShellFile, compatibleShell).candidates.length, 0);
assert.equal(analyze(appShellFile, compatibleShell).exemptions.length, 1);
const extraInShell = compatibleShell.replace('{return', `{const extra=${unexpected};return`);
assert.equal(analyze(appShellFile, extraInShell).candidates[0].value, legacy + '-unexpected',
  'The image compatibility function does not exempt its other strings');
cases++;
const misplacedImage = compatibleShell.replace('{return', `{const extra=${historicalImage};return`);
assert.equal(analyze(appShellFile, misplacedImage).candidates.length, 1,
  'Even an identical image prefix is exempt only as the split argument');
assert.equal(analyze('ordinary-module.js', compatibleShell).candidates.length, 1,
  'A same-named function in another module is not a compatibility exception');
cases++;
const migrationFile = path.join(projectRoot, 'frontend/assets/linger-legacy-storage.js');
const migration = fs.readFileSync(migrationFile, 'utf8');
const normalMigration = analyze(migrationFile, migration, { collectStrings: true });
assert.equal(normalMigration.obfuscated, false);
assert.equal(normalMigration.candidates.length, 0);
assert.equal(normalMigration.exemptions.length, 4, 'Only the namespace initializer and three mapped diagnostic keys are exempt');
cases++;
const extraMigration = migration.replace('  const fields = {', `  const extra=${unexpected};\n  const fields = {`);
assert.notEqual(extraMigration, migration, 'The migration injection point exists');
assert.equal(analyze(migrationFile, extraMigration).candidates[0].value, legacy + '-unexpected',
  'The migration file does not exempt additional project names');
cases++;
const extraAlias = migration.replace('  const fields = {', `  const fields = { [${unexpected}]: 'hasLegacyPeerStamp',`);
assert.equal(analyze(migrationFile, extraAlias).candidates[0].value, legacy + '-unexpected',
  'An arbitrary alias with an allowed destination is not exempt');
cases++;
const nestedNamespace = migration.replace('  const fields = {', `  function unrelated(){const oldName=${JSON.stringify('p')}+${JSON.stringify('chat')};}\n  const fields = {`);
assert.equal(analyze(migrationFile, nestedNamespace).candidates[0].value, legacy,
  'A nested declaration using the expected variable name is not the migration initializer');
assert.equal(analyze('unrelated/linger-legacy-storage.js', migration).exemptions.length, 0,
  'The migration filename alone does not grant exceptions');
cases++;
console.log(`Runtime purity and coverage passed: ${cases} positive/negative cases; effects, dynamic calls, ordinary modules and exact compatibility positions checked.`);
