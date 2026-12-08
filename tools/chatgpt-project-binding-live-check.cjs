// Exercise real project selection and first-send staging, with Send removed.
// Uses the existing desktop CDP transport without viewport emulation.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const cwd = path.resolve(__dirname, '..').replaceAll('\\', '/');
let source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
source = source.replace('return { create, ', 'return { currentThread: threadId, projectForProbe: projectOf, create, ');
const marker = '    button.click();\n    submitted = true;';
assert.equal(source.split(marker).length, 2, 'Exactly one Send control must be removed');
const probe = source.replace(marker,
  '    return { ok: true, probe: true, project: selectedProject(composer), staged: textOf(composer) };\n    submitted = true;');
const receipt = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_send_receipt.js'), 'utf8');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
async function run(body) {
  const key = 'project-binding-probe-' + Date.now() + '-' + Math.random();
  let result = await evaluate(`${receipt}({ key: ${JSON.stringify(key)}, action: 'start', timeoutMs: 20000,
    run: async control => { ${body} } })`);
  const started = Date.now();
  while (result.state === 'pending' && Date.now() - started < 22000) {
    await sleep(100);
    result = await evaluate(`${receipt}({ key: ${JSON.stringify(key)} })`);
  }
  if (result.state !== 'done') {
    await evaluate(`${receipt}({ key: ${JSON.stringify(key)}, action: 'cancel' })`);
    throw Error('Project binding probe timed out');
  }
  await evaluate(`window.__lingerChatgptSendReceipts.delete(${JSON.stringify(key)})`);
  return result.result;
}
(async () => {
  const initial = await evaluate(`(() => { const ui = ${source}; return { thread: ui.currentThread(),
    projects: [...document.querySelectorAll('[data-app-action-sidebar-project-row]')]
      .filter(n => n.getBoundingClientRect().width > 0).map(ui.projectForProbe).filter(Boolean) }; })()`);
  const original = initial.thread;
  assert.ok(original, 'An existing desktop thread is required so navigation can be restored');
  const normalize = value => value.replaceAll('\\', '/').replace(/\/+$/, '').toLowerCase();
  const other = initial.projects.find(project => normalize(project.cwd) !== normalize(cwd));
  assert.ok(other, 'A second local project is required to reproduce the wrong remembered project');
  const cases = [];
  try {
    for (const phone of [false, true]) {
      // Seed a different native project first, reproducing the reported default.
      const seeded = await run(`const ui = ${source}; ui.setScheduler(control);
        return ui.create({ allowDraft: true, cwd: ${JSON.stringify(other.cwd)}, canSubmit: control.canSubmit });`);
      assert.equal(seeded.ok, true, JSON.stringify(seeded));
      const result = await run(`const ui = ${probe}; ui.setScheduler(control);
        return ui.send({ ...control, threadId: 'draft-project-binding-probe', focus: 'new',
          cwd: ${JSON.stringify(cwd)}, text: 'Linger project binding no-submit probe', phone: ${phone} });`);
      assert.equal(result.probe, true, JSON.stringify(result));
      assert.equal(result.project.type, 'local');
      assert.equal(result.staged, 'Linger project binding no-submit probe');
      cases.push({ phone, fromProject: seeded.project.id, toProject: result.project.projectId, reachedSend: true });
      assert.notEqual(result.project.projectId, seeded.project.id);
    }
  } finally {
    const restored = await run(`const ui = ${source}; ui.setScheduler(control); return ui.openThread(${JSON.stringify(original)});`);
    assert.equal(restored.ok, true, 'Restore exact original desktop thread: ' + JSON.stringify(restored));
  }
  const result = { ok: true, cwd, cases, promptsSent: 0, originalThreadRestored: true };
  const output = path.join(__dirname, '../.linger-recon/chatgpt-project-binding-live-result.json');
  fs.mkdirSync(path.dirname(output), { recursive: true });
  fs.writeFileSync(output, JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result));
})().catch(error => { console.error(error); process.exitCode = 1; });
