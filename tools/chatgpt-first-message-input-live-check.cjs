// Exercise real new-chat input, with submission removed before CDP evaluation.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
let source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const submit = '    button.click();\n    submitted = true;';
assert.equal(source.split(submit).length, 2);
source = source.replace(submit, '    return { ok: true, probe: true };\n    submitted = true;');
source = source.replace('return fail("input-not-accepted")', 'return { ok: false, reason: "input-not-accepted", read: textOf(composer), expected: text }');
// Each case gets its own CDP budget; batching navigation ten times in one
// Runtime.evaluate can outlive the transport timeout even when every case passes.
const run = (phone, text) => evaluate(`(async () => {
  const ui = ${source};
  const rows = () => Array.from(document.querySelectorAll('[data-app-action-sidebar-thread-id]'));
  const old = rows().find(n => n.getAttribute('data-app-action-sidebar-thread-selected') === 'true' && n.getBoundingClientRect().width > 0)?.getAttribute('data-app-action-sidebar-thread-id');
  let box;
  const started = Date.now();
  try {
    const result = await ui.send({ threadId: 'draft-input-probe', text: ${JSON.stringify(text)}, phone: ${phone}, focus: 'new' });
    // Only clear text this probe inserted, never an unrelated preserved draft.
    if (!['composer-not-empty', 'new-chat-not-ready', 'no-new-chat'].includes(result.reason))
      box = Array.from(document.querySelectorAll('[data-codex-composer]')).find(n => n.getBoundingClientRect().width > 0);
    return { phone: ${phone}, result, elapsed: Date.now() - started, actual: box?.innerText, html: box?.innerHTML,
      buttons: result.probe ? undefined : Array.from(box?.closest('[data-composer-surface-variant], [data-codex-composer-root], form')?.querySelectorAll('button') || []).map(n => ({
        label: n.getAttribute('aria-label') || n.innerText, disabled: n.disabled, ariaDisabled: n.getAttribute('aria-disabled'), width: n.getBoundingClientRect().width,
      })) };
  } finally {
    if (box) {
      box.focus();
      const range = document.createRange(); range.selectNodeContents(box);
      const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
      document.execCommand('delete');
    }
    rows().find(n => n.getAttribute('data-app-action-sidebar-thread-id') === old)?.click();
  }
})()`);
(async () => {
  let cases = 0;
  for (const phone of [false, true]) for (const text of [
    '中文首句验证', 'first line\nsecond line', 'paragraph one\n\nparagraph two',
    '  leading space', '图片路径 C:/test/image.png',
    '图文首句验证\n\n请用 read_file 打开下面的图片后再回答。\n[Image #1: C:/test/image.png]',
  ]) {
    const row = await run(phone, text);
    assert.equal(row.result?.probe, true, JSON.stringify(row));
    cases++;
    console.log(JSON.stringify({ case: cases, phone, elapsed: row.elapsed }));
  }
  console.log(JSON.stringify({ ok: true, cases, pc: true, phone: true, promptsSent: 0 }));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
