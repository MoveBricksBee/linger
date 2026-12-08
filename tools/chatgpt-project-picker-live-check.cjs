// Exercise delayed picker mounting against the native renderer's actual props.
// No navigation, prompt submission, model changes or draft edits.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const receipt = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_send_receipt.js'), 'utf8');
const key = 'project-picker-probe-' + Date.now();
(async () => {
  let result = await evaluate(`${receipt}({ key: ${JSON.stringify(key)}, action: 'start', timeoutMs: 15000,
    run: async control => {
      const ui = ${source};
      const editor = [...document.querySelectorAll('[data-codex-composer]')].find(n =>
        n.getBoundingClientRect().width > 0 && !n.closest("[inert], [aria-hidden='true'], [data-app-shell-active-page='false']"));
      if (!editor) throw Error('No native composer; left untouched');
      const snapshot = () => JSON.stringify({ html: editor.innerHTML,
        attachments: editor.closest('[data-codex-composer-root]')?.querySelector('[data-composer-attachments]')?.innerHTML || '' });
      const before = snapshot();
      const baseline = await ui.models({ readOnly: true });
      if (!baseline.ok) throw Error('Native picker is unavailable: ' + JSON.stringify(baseline));
      let reads = 0;
      const delayedDocument = new Proxy(document, { get(target, name) {
        if (name === 'querySelectorAll') return selector => selector === '[data-codex-intelligence-trigger]' && ++reads <= 8
          ? [] : target.querySelectorAll(selector);
        const value = Reflect.get(target, name, target);
        return typeof value === 'function' ? value.bind(target) : value;
      } });
      const delayed = (document => ${source})(delayedDocument);
      delayed.setScheduler(control);
      const applied = await delayed.models({ model: baseline.model, composer: editor,
        canApply: () => !control.canSubmit() ? 'send-expired' : !editor.isConnected ? 'thread-not-active' : '' });
      if (!applied.ok) throw Error('Delayed native picker failed: ' + JSON.stringify(applied));
      const after = await ui.models({ readOnly: true });
      for (const name of ['threadId', 'model', 'effort', 'serviceTier']) {
        if (after[name] !== baseline[name]) throw Error('Native setting changed: ' + name);
      }
      if (snapshot() !== before) throw Error('Native draft changed');
      return { ok: true, delayedPickerReads: 8, observedPickerReads: reads,
        draftAndAttachmentsPreserved: true, modelPreferencesChanged: false, promptsSent: 0 };
    } })`);
  const start = Date.now();
  while (result.state === 'pending' && Date.now() - start < 17000) {
    await new Promise(resolve => setTimeout(resolve, 100));
    result = await evaluate(`${receipt}({ key: ${JSON.stringify(key)} })`);
  }
  assert.equal(result.state, 'done', JSON.stringify(result));
  assert.equal(result.result?.ok, true, JSON.stringify(result));
  fs.writeFileSync(path.join(__dirname, '../.linger-recon/chatgpt-project-picker-live-result.json'), JSON.stringify(result.result, null, 2));
  console.log(JSON.stringify(result.result));
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await evaluate(`${receipt}({ key: ${JSON.stringify(key)}, action: 'cancel' });
    window.__lingerChatgptSendReceipts.delete(${JSON.stringify(key)});`).catch(() => {});
});
