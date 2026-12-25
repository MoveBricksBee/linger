'use strict';
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { mkdtempSync, rmSync, writeFileSync, existsSync } = require('node:fs');
const { join } = require('node:path');
const { pathToFileURL } = require('node:url');
const { tmpdir } = require('node:os');
const { spawnSync } = require('node:child_process');

const chrome = process.env.LINGER_TEST_CHROME || [
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome', '/usr/bin/chromium',
  join(process.env.PROGRAMFILES || '', 'Google/Chrome/Application/chrome.exe')
].find(p => existsSync(p));
const asset = ext => pathToFileURL(join(__dirname, '../../frontend/assets/linger-workflows.' + ext)).href;

// Chrome loads the shipped application and stylesheet. Only data returned by
// the Tauri bridge and mobile API is substituted. Each run gets a fresh id.
function install(phone) {
  const runs = [];
  const step = { id:'plan', name:'计划', role:'plan', target:{engine:'chatgpt'}, instruction:'计划', inputs:[] };
  const definition = { schemaVersion:1, id:'template', revision:1, name:'测试工作流', steps:[step],
    workspace:'/tmp', runtimeFiles:[], verificationCommands:[], limits:{runTimeoutMs:600000} };
  const catalog = { capabilities:[{engine:'chatgpt', workflowReady:true, supportedRoles:['plan']}], unavailableClients:[] };
  const templates = [definition];
  if (phone) window.lingerMobileApi = async () => ({runs, templates, catalog, events:[]});
  else window.__TAURI_INTERNALS__ = { invoke:async name => ({
    workflow_runs:runs, workflow_list:templates, workflow_catalog:catalog, workflow_events:[], session_link_states:[]
  })[name] || {} };
  window.renderCases = async () => {
    const result = {};
    for (const [id, changes] of Object.entries({
      eligible:{}, longWait:{createdAt:Date.now()-3610000, totalQuotaWaitMs:3600000},
      expired:{createdAt:Date.now()-4210000, totalQuotaWaitMs:3600000},
      manual:{manualReview:{submittedAt:Date.now(), snapshotPending:false}},
      unknown:{outbox:'unknown'}, dispatching:{outbox:'dispatching'},
      stopped:{status:'stopped', reason:'waiting_quota:rate_limit_exceeded'},
      waiting:{status:'waiting_quota', reason:'waiting_quota:rate_limit_exceeded', quotaWait:{nextCheckAtMs:Date.now()+5000}},
    })) {
      runs.push({id, definition, revision:1, status:'needs_input', reason:'quota_bound_account_missing',
        createdAt:Date.now()-1000, updatedAt:Date.now(), currentStep:0, requirement:'写计划',
        attempts:[{stepIndex:0, status:'failed', outbox:changes.outbox || 'accepted', dispatchId:'d-'+id}],
        sessions:{plan:'chatgpt-a'}, artifacts:[], outputs:{}, ...changes});
    }
    for(const {id} of runs) {
      await window.lingerWorkflows.openRun(id);
      const view = document.querySelector('.wf-run-page');
      if (!view || window.lingerWorkflows.state.run?.id !== id) throw Error('Failed to open '+id+' '+document.body.innerText.slice(-300));
      const visible = selector => [...view.querySelectorAll(selector)].some(n=>!n.disabled && n.getClientRects().length);
      result[id] = { edit:visible('.wf-run-retarget'), answer:visible('[data-wf-answer]'),
        expired:view.innerText.includes('超过总运行时限'), retry:view.innerText.includes('立即重试'),
        auto:/自动继续|自动检测备用账号|将自动续跑/.test(view.innerText) };
    }
    return result;
  };
}

function inspect(phone) {
  if (!chrome) throw Error('Set LINGER_TEST_CHROME to a Chrome or Chromium executable');
  const dir = mkdtempSync(join(tmpdir(),'workflow-quota-ui-'));
  try {
    const file = join(dir,'fixture.html');
    writeFileSync(file,`<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="${asset('css')}">
      <body><script>(${install})(${phone})</script><script src="${asset('js')}"></script>
      <script>addEventListener('load',async()=>{
        let report;
        try {report=await renderCases()} catch(e) {report={error:String(e),stack:e.stack}}
        document.body.innerHTML='<pre id="result">'+encodeURIComponent(JSON.stringify(report))+'</pre>';
      })</script></body>`);
    const p = spawnSync(chrome, ['--headless','--disable-background-networking','--no-first-run',
      '--disable-extensions','--no-default-browser-check','--user-data-dir='+join(dir,'profile'),
      '--window-size='+(phone?'412,915':'1340,900'),'--virtual-time-budget=3000','--dump-dom',pathToFileURL(file).href],
      {windowsHide:true,encoding:'utf8',timeout:25000,maxBuffer:4*1024*1024});
    if (p.error) throw p.error;
    const match = p.stdout.match(/<pre id="result">([^<]+)<\/pre>/);
    if (p.status !== 0 || !match) throw Error(p.stderr.slice(-600)+' '+p.stdout.slice(-300));
    const report = JSON.parse(decodeURIComponent(match[1]));
    if (report.error) throw Error(report.error+' '+report.stack);
    return report;
  } finally { rmSync(dir,{recursive:true,force:true,maxRetries:5}); }
}
for (const phone of [false,true]) {
  const label = phone ? '手机' : '桌面';
  let result;
  const data = () => result ||= inspect(phone);
  test(label+' · 等待一小时后仍可在有效预算内重试',()=>{
    assert.equal(data().eligible.answer,true);
    assert.equal(data().longWait.expired,false);
    assert.equal(data().longWait.answer,true);
  });
  test(label+' · 有效时间用尽后阻止重试',()=>{
    assert.equal(data().expired.expired,true);
    assert.equal(data().expired.answer,false);
  });
  test(label+' · 停止后不再提示自动继续',()=>{
    assert.equal(data().waiting.retry,true);
    assert.equal(data().stopped.retry,false);
    assert.equal(data().stopped.auto,false);
  });
  if (!phone) {
    test('桌面 · 额度转人工后可修改当前步骤',()=>{
      assert.equal(data().waiting.edit,true);
      assert.equal(data().eligible.edit,true);
    });
    test('桌面 · 未决投递和手动复审不可改绑',()=>{
      for(const id of ['manual','unknown','dispatching','stopped']) assert.equal(data()[id].edit,false,id);
    });
  }
}
