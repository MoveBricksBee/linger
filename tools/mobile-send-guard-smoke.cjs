'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/mobile/web/app.js'), 'utf8');
function extract(name) {
  const at = source.search(new RegExp('(?:async )?function ' + name + '\\('));
  assert.ok(at >= 0, name);
  const start = source.indexOf('{', at);
  let depth = 0;
  for (let i = start; i < source.length; i++) {
    if (source[i] === '{') depth++;
    if (source[i] === '}' && --depth === 0) return source.slice(at, i + 1);
  }
  throw Error('Unclosed ' + name);
}
async function main() {
for (const blocked of ['decision', 'deferred-decision', 'model', 'session-model', 'sending', 'first-reply', 'lifecycle', 'missing-view']) {
  const input = { value: 'Keep this question', disabled: blocked === 'decision', getBoundingClientRect: () => ({}) };
  const image = { name: 'kept.png', mimeType: 'image/png', data: 'a2VwdA==' };
  const notices = [];
  const context = {
    view: blocked === 'missing-view' ? null : 'chatgpt-fixture',
    sending: blocked === 'sending', firstRepliesInFlight: new Set(blocked === 'first-reply' ? ['chatgpt-fixture'] : []),
    composerImages: [image], frame: {},
    chatgptModelSaves: new Set(blocked === 'model' ? ['chatgpt-fixture'] : []),
    sessionModelBusy: blocked === 'session-model', sessionModelSavingId: 'chatgpt-fixture',
    lifecycleBlocked: () => blocked === 'lifecycle',
    lingerMobileComposerLiveOf: () => ({ pendingDecision: blocked.endsWith('decision') ? {} : null }),
    $: () => input, showToast: message => notices.push(message), renderAttachStrip() {},
  };
  vm.createContext(context);
  const functions = ['sendingInView', 'modelSavingInView', 'sendBlockedInView', 'sendText', 'sendReply'].map(extract);
  vm.runInContext(functions.join('\n') + '\nthis.submit=sendReply;', context);
  await awaitRun(context, input, image, blocked);
  assert.deepEqual(notices, blocked === 'deferred-decision' ? ['请先处理当前决策'] : []);
}
console.log('PASS: blocked mobile sends retain text and exact image bytes');
}
async function awaitRun(context, input, image, blocked) {
  await context.submit();
  assert.equal(input.value, 'Keep this question', blocked + ': text is retained');
  assert.equal(context.composerImages.length, 1, blocked + ': image is retained');
  assert.equal(context.composerImages[0], image, blocked + ': image bytes are retained');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
