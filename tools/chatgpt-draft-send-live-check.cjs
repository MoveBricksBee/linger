// Exercise the actual native editor while replacing submission with a probe.
// Both failure rollback and simulated post-send restoration send zero prompts.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
let source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
source = source.replace('return { create, ', 'return { currentThread: threadId, create, ');
// A busy native thread may expose Queue instead of Send. This test exercises
// native document transactions only, with a synthetic submit control.
const controlStart = source.indexOf('    const button = await until(() => Array.from(surface.querySelectorAll("button"))');
const controlEnd = source.indexOf('    if (!button) return fail("send-not-ready");', controlStart);
assert.ok(controlStart > 0 && controlEnd > controlStart);
source = source.slice(0, controlStart) + '    const button = { click() {} };\n' + source.slice(controlEnd);
const marker = '    button.click();\n    submitted = true;';
assert.equal(source.split(marker).length, 2, 'Exactly one send control is removed');
const failure = source.replace(marker, '    return { ok: false, reason: "probe-before-submit", staged: textOf(composer) };\n    submitted = true;');
const success = source.replace(marker, '    writeComposer(composer, "");\n    submitted = true;');

evaluate(`(async () => {
  const ui = () => ${failure};
  const simulated = () => ${success};
  const targetId = ui().currentThread();
  if (!targetId) throw Error('No active native thread for the no-submit editor probe');
  const pause = () => new Promise(resolve => setTimeout(resolve, 100));
  const box = () => Array.from(document.querySelectorAll('[data-codex-composer]')).find(n => n.getBoundingClientRect().width > 0);
  const text = () => box()?.pmViewDesc?.node?.textBetween(0, box().pmViewDesc.node.content.size, '\\n') || '';
  const write = (value, html = null) => {
    if (ui().currentThread() !== targetId) throw Error('Native thread changed; probe left its draft untouched');
    const editor = box(); editor.focus();
    const range = document.createRange(); range.selectNodeContents(editor);
    const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
    document.execCommand(html != null ? 'insertHTML' : value ? 'insertText' : 'delete', false, html ?? value);
    editor.dispatchEvent(new InputEvent('input', { bubbles: true, data: value, inputType: 'insertReplacementText' }));
  };
  let original, ready = false;
  const cases = [];
  try {
    if (!box()) throw Error('Native composer is unavailable');
    if (box().closest('[data-composer-surface-variant]')?.querySelector('[data-composer-attachments]')?.children.length) throw Error('Probe thread has attachments; left untouched');
    original = { text: text(), html: box().innerHTML, doc: JSON.stringify(box().pmViewDesc.node.toJSON()) };
    ready = true;
    for (const phone of [false, true]) {
      for (const value of ['', '电脑草稿\\n\\n保留空行和空格  ']) {
        write(value); await pause();
        const before = JSON.stringify(box().pmViewDesc.node.toJSON());
        const result = await ui().send({ threadId: targetId, text: '手机端如何使用', phone, focus: 'thread' });
        if (result.reason !== 'probe-before-submit' || result.staged !== '手机端如何使用') throw Error('Probe did not reach the prepared send: ' + JSON.stringify(result));
        if (JSON.stringify(box().pmViewDesc.node.toJSON()) !== before) throw Error('Failure did not restore the exact native draft document');
        cases.push({ phone, draft: !!value, path: 'failure', restored: true });
        const sent = await simulated().send({ threadId: targetId, text: '换个问题重试', phone, focus: 'thread' });
        if (!sent.ok || JSON.stringify(box().pmViewDesc.node.toJSON()) !== before) throw Error('Post-send draft restoration failed');
        cases.push({ phone, draft: !!value, path: 'simulated-success', restored: true });
      }
    }
    return { ok: true, cases, promptsSent: 0 };
  } finally {
    if (ready && ui().currentThread() === targetId) {
      write(original.text, original.html); await pause();
      if (JSON.stringify(box().pmViewDesc.node.toJSON()) !== original.doc) throw Error('Original native document was not restored');
    }
  }
})()`, 45000).then(result => {
  assert.equal(result.ok, true);
  assert.equal(result.cases.length, 8);
  console.log(JSON.stringify(result));
}).catch(error => { console.error(error.message); process.exitCode = 1; });
