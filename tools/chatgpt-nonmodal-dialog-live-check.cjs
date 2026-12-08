// Exercise dialog classification in the native renderer without navigation,
// editor changes, approvals, or model prompts. Remove only our probe element.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const output = path.resolve(process.argv[2] || path.join(__dirname, '../.linger-recon/nonmodal-send-20261104/live-guard.json'));
(async () => {
  const result = await evaluate(`(async () => {
    const ui = ${source};
    const existing = Array.from(document.querySelectorAll('[role=dialog], [role=alertdialog]')).map(node => {
      const rect = node.getBoundingClientRect();
      return { modal: node.getAttribute('aria-modal'), profile: node.hasAttribute('data-orbit-profile'),
        visible: rect.width > 0 && rect.height > 0 && !node.closest('[inert], [aria-hidden=true], [data-app-shell-active-page=false]') };
    });
    if (existing.some(node => node.visible && node.modal !== 'false')) throw Error('A native confirmation needs attention before this probe');
    const probe = document.createElement('div');
    probe.setAttribute('role', 'dialog');
    probe.setAttribute('aria-modal', 'false');
    probe.style.cssText = 'position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;pointer-events:none';
    document.body.appendChild(probe);
    try {
      const nonmodal = await ui.openThread('linger-nonmodal-probe');
      probe.setAttribute('aria-modal', 'true');
      const modal = await ui.openThread('linger-nonmodal-probe');
      probe.style.visibility = 'hidden';
      const hidden = await ui.openThread('linger-nonmodal-probe');
      probe.style.visibility = 'visible';
      probe.removeAttribute('aria-modal');
      const unspecified = await ui.openThread('linger-nonmodal-probe');
      return { existing, nonmodal, modal, hidden, unspecified, promptsSent: 0, navigationClicks: 0,
        viewport: {width:innerWidth,height:innerHeight,dpr:devicePixelRatio} };
    } finally { probe.remove(); }
  })()`);
  assert.equal(result.nonmodal.reason, 'no-thread', 'A nonmodal profile does not stop target validation');
  assert.equal(result.modal.reason, 'native-dialog-open', 'Real modal confirmations still block');
  assert.equal(result.hidden.reason, 'no-thread', 'CSS-hidden confirmations do not block');
  assert.equal(result.unspecified.reason, 'native-dialog-open', 'Older confirmations without modality remain guarded');
  fs.mkdirSync(path.dirname(output), { recursive: true });
  fs.writeFileSync(output, JSON.stringify({passed:true,...result}, null, 2));
  console.log(JSON.stringify({passed:true,...result,output}));
})().catch(error => { console.error(error.stack); process.exitCode = 1; });
