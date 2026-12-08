// Verify the embedded Ultra/Full access selection in an empty native draft.
// No prompts are submitted; restore its options and the previously active page.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const run = body => evaluate(`(async () => { const ui = ${source}; ${body} })()`, 20000);
(async () => {
  const before = await run('return await ui.models({readOnly:true});');
  assert.equal(before.ok, true);
  assert.ok(before.threadId, 'Use an existing exact native thread');
  const created = await run('return await ui.create({allowDraft:false});');
  assert.equal(created.ok, true, JSON.stringify(created));
  const draftBefore = await run('return await ui.models({readOnly:true});');
  await evaluate(`(() => {window.__lingerUltraAccessClicks=0;window.__lingerUltraAccessProbe=e=>{
    const button=e.target.closest('button');
    if(button?.closest('[role=dialog], [role=alertdialog]') && /^(使用完整访问权限|Use full access)$/i.test(button.innerText.trim())) window.__lingerUltraAccessClicks++;
  };document.addEventListener('click',window.__lingerUltraAccessProbe,true);})()`);
  let report;
  try {
    const result = await run(`return await ui.models(${JSON.stringify({
      model: draftBefore.model, effort: 'ultra', serviceTier: draftBefore.serviceTier })});`);
    const dialogs = await evaluate(`Array.from(document.querySelectorAll('[role=dialog], [role=alertdialog]')).map(n => ({title:n.querySelector('h1,h2,[role=heading]')?.textContent, text:n.innerText, buttons:Array.from(n.querySelectorAll('button')).map(b=>b.innerText)}))`);
    const permissions = await evaluate(`Array.from(document.querySelectorAll('button')).filter(n=>n.getBoundingClientRect().width>0 && /^(更改权限|Change permissions)$/i.test(n.getAttribute('aria-label')||'')).map(n=>n.innerText.trim())`);
    const fullAccessClicks = await evaluate('window.__lingerUltraAccessClicks');
    report = { ok: result.ok === true && result.effort === 'ultra' && dialogs.length === 0,
      threadId: before.threadId, result, dialogs, permissions, fullAccessClicks, promptsSent: 0 };
    assert.equal(report.ok, true, JSON.stringify(report));
    assert.ok(permissions.some(label => /^(完全访问|完整访问权限|Full access)$/i.test(label)), 'Native permissions must show Full access');
  } finally {
    await evaluate(`document.removeEventListener('click',window.__lingerUltraAccessProbe,true);delete window.__lingerUltraAccessProbe;delete window.__lingerUltraAccessClicks;`);
    const restored = await run(`return await ui.models(${JSON.stringify({
      model: draftBefore.model, effort: draftBefore.effort, serviceTier: draftBefore.serviceTier })});`);
    const reopened = await run(`return await ui.openThread(${JSON.stringify(before.threadId)});`);
    report ||= { ok: false, promptsSent: 0 };
    report.previousOptionsRestored = restored.ok === true && restored.effort === draftBefore.effort;
    report.previousPageRestored = reopened.ok === true;
    const output = path.join(__dirname, '../.linger-recon/ultra-full-access-live.json');
    fs.mkdirSync(path.dirname(output), { recursive: true });
    fs.writeFileSync(output, JSON.stringify(report, null, 2));
    console.log(JSON.stringify({ ...report, result: report.result && {
      ok: report.result.ok, reason: report.result.reason, effort: report.result.effort,
      model: report.result.model, serviceTier: report.result.serviceTier }, output }));
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
