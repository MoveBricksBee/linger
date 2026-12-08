// Real DOM regression for hidden overlays and dialogs appearing during a send.
// Uses a private headless browser; no native windows or model calls.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_desktop_ui.js'), 'utf8');
const cases = [
  {name:'visible-nonmodal', modal:'false'},
  {name:'hidden-modal', modal:'true', visibility:'hidden'},
  {name:'collapsed-modal', modal:'true', visibility:'collapse'},
  {name:'visible-modal', modal:'true', reason:'native-dialog-open'},
  {name:'legacy-modal', reason:'native-dialog-open'},
  {name:'modal-during-input', late:'input', modal:'true', reason:'native-dialog-open'},
  {name:'modal-during-button-wait', late:'wait', modal:'true', reason:'native-dialog-open'},
  {name:'nonmodal-during-input', late:'input', modal:'false'},
  {name:'nonmodal-during-button-wait', late:'wait', modal:'false'},
];
(async () => {
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const failures = [], passed = [], pageErrors = [];
  try {
    const page = await browser.newPage();
    page.on('pageerror', error => pageErrors.push(error.message));
    for (const phone of [false,true]) for (const test of cases) {
      await page.setContent('<button data-app-action-sidebar-thread-id="thread" data-app-action-sidebar-thread-selected="true">thread</button>' +
        '<main data-codex-history-swipe-page><form data-composer-surface-variant="default">' +
        '<textarea data-codex-composer aria-label="消息"></textarea><button id="send" type="button" disabled>发送</button></form></main>');
      const result = await page.evaluate(async ({source, test, phone}) => {
        const box = document.querySelector('textarea'), button = document.querySelector('#send');
        let sends = 0, ticks = 0, shown = false;
        box.value = 'original native draft';
        const showDialog = () => {
          if (shown) return;
          shown = true;
          const dialog = document.createElement('div');
          dialog.setAttribute('role','dialog');
          if (test.modal) dialog.setAttribute('aria-modal',test.modal);
          dialog.style.cssText = 'width:100px;height:100px;visibility:' + (test.visibility || 'visible');
          document.body.append(dialog);
        };
        if (!test.late) showDialog();
        box.addEventListener('input', () => {
          if (test.late === 'input') showDialog();
          button.disabled = test.late === 'wait' || !box.value;
        });
        button.onclick = () => { sends++; box.value = ''; };
        const ui = eval(source);
        ui.setScheduler({pause:async () => {
          ticks++;
          if (test.late === 'wait') { showDialog(); button.disabled = false; }
        }});
        const result = await ui.send({threadId:'thread',focus:'thread',text:'queued question',phone});
        return {result,sends,draft:box.value,ticks};
      }, {source,test,phone});
      try {
        assert.equal(result.result.ok,!test.reason);
        assert.equal(result.sends,test.reason ? 0 : 1);
        if (test.reason) assert.equal(result.result.reason,test.reason);
        assert.equal(result.draft,'original native draft','Preserve the existing native draft');
        passed.push({phone,name:test.name});
      } catch (error) { failures.push({phone,test:test.name,...result,error:error.message}); }
    }
    assert.deepEqual(pageErrors,[]);
    console.log(JSON.stringify({passed:passed.length,failures,pageErrors}));
    assert.equal(failures.length,0,'Hidden overlays and late confirmations must not break the send transaction');
  } finally { await browser.close(); }
})().catch(error => {console.error(error.stack);process.exitCode=1;});
