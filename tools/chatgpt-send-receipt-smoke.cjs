// Exercise the actual renderer receipt across lost CDP responses and timeouts.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '../src-tauri/src/platforms/chatgpt_send_receipt.js'), 'utf8');
const settle = () => new Promise(resolve => setImmediate(resolve));
(async () => {
  let now = 1000;
  const window = {};
  const receipt = vm.runInNewContext(source, { window, Date: { now: () => now } });
  let clicks = 0, finish;
  const accepted = { ok: true, how: 'composer', threadId: 'exact-thread' };
  const run = async control => {
    assert.equal(control.canSubmit(), true);
    clicks++;
    control.onSubmitted(accepted);
    return new Promise(resolve => { finish = resolve; });
  };
  // Simulate the initial response being dropped. Polling recovers the same task.
  receipt({ key: 'lost-response', action: 'start', run });
  await settle();
  assert.equal(receipt({ key: 'lost-response' }).state, 'pending');
  receipt({ key: 'lost-response', action: 'start', run });
  await settle();
  assert.equal(clicks, 1, 'Reconnecting must never click Send twice');
  assert.equal(receipt({ key: 'lost-response', action: 'cancel' }).result.ok, true,
    'A successful click is retained while binding or draft restoration is delayed');
  finish(accepted); await settle();
  assert.equal(receipt({ key: 'lost-response' }).result.threadId, 'exact-thread');
  assert.equal(clicks, 1);

  const lateReceipt=vm.runInNewContext(source,{window:{},Date:{now:()=>now}});
  let upgrade, finishLate, lateClicks=0;
  lateReceipt({key:'late-first-send',action:'start',run:async c=>{
    lateClicks++;
    upgrade=c.onSubmitted;
    c.onSubmitted({ok:true,how:'composer',threadId:''});
    return new Promise(resolve=>{finishLate=resolve;});
  }});
  await settle();
  assert.equal(lateReceipt({key:'late-first-send',action:'cancel'}).result.threadId,'');
  const beforeIdentityRead=lateClicks;
  upgrade(accepted);
  const lateIdentity=lateReceipt({key:'late-first-send',action:'identity'});
  assert.equal(lateIdentity.result?.threadId,'exact-thread','Read the exact late receipt while draft cleanup is still pending');
  assert.equal(lateIdentity.state,'pending');
  const absentIdentity=lateReceipt({key:'never-sent',action:'identity'});
  assert.equal(absentIdentity.state,'missing');
  assert.equal(lateClicks,beforeIdentityRead,'Identity reads never start or repeat a send');
  upgrade({ok:true,how:'composer',threadId:''});
  assert.equal(lateReceipt({key:'late-first-send',action:'identity'}).result?.threadId,'exact-thread',
    'A delayed weak acknowledgement cannot erase an already confirmed identity');
  const confirmedId='aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee';
  upgrade({ok:true,how:'composer',threadId:confirmedId});
  for (const weak of ['client-new-thread:pending','11111111-2222-3333-4444-555555555555']) {
    upgrade({ok:true,how:'composer',threadId:weak});
    assert.equal(lateReceipt({key:'late-first-send',action:'identity'}).result.threadId,confirmedId,
      'Provisional or conflicting receipts cannot replace the confirmed owner');
  }
  upgrade({ok:true,how:'composer',threadId:'local:'+confirmedId});
  upgrade({ok:true,how:'composer',threadId:'client-new-thread:late'});
  assert.equal(lateReceipt({key:'late-first-send',action:'identity'}).result.threadId,'local:'+confirmedId,
    'The local namespace around a backend UUID retains its confirmed identity');
  finishLate(accepted); await settle();

  let control, resume;
  receipt({ key: 'cancel-before-click', action: 'start', run: async c => {
    control = c;
    await new Promise(resolve => { resume = resolve; });
    if (!c.canSubmit()) return { ok: false, reason: 'send-expired' };
    clicks++;
  } });
  await settle();
  assert.equal(receipt({ key: 'cancel-before-click', action: 'cancel' }).result.reason, 'send-expired');
  assert.equal(control.canSubmit(), false);
  resume(); await settle();
  assert.equal(clicks, 1, 'A resumed cancelled task cannot submit late');

  receipt({ key: 'expired', action: 'start', run: c => { control = c; return new Promise(() => {}); } });
  await settle(); now += 31000;
  assert.equal(control.canSubmit(), false, 'The guard expires even if CDP cannot deliver cancellation');
  receipt({ key: 'exception', action: 'start', run: () => { throw Error('renderer failure'); } });
  await settle();
  assert.equal(receipt({ key: 'exception' }).result.reason, 'send-interrupted');
  assert.equal(receipt({ key: 'reloaded' }).state, 'missing');
  let driven = 0;
  receipt({ key: 'background', action: 'start', run: async c => {
    for (let step = 0; step < 4; step++) { await c.pause(); driven++; }
    return { ok: true };
  } });
  await settle();
  assert.equal(driven, 0);
  receipt({ key: 'background', action: 'identity' });
  await settle();
  assert.equal(driven, 0, 'Background identity reads never advance pending UI work');
  for (let step = 0; step < 4; step++) {
    receipt({ key: 'background' });
    await settle();
    assert.equal(driven, step + 1);
  }
  assert.equal(receipt({ key: 'background' }).result.ok, true);

  let finishApi, apiCalls = 0;
  window.__lingerChatgpt = {send:async () => {
    apiCalls++;
    await new Promise(resolve => { finishApi = resolve; });
    return accepted;
  }};
  const uiSource = fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_desktop_ui.js'),'utf8');
  const ui = vm.runInNewContext(uiSource,{window,globalThis:window,document:{querySelectorAll:()=>[]},Date});
  const apiRun = control => {
    ui.setScheduler(control);
    return ui.send({...control,threadId:'exact-thread',text:'one API question',phone:true,focus:'thread'});
  };
  receipt({key:'pending-api',action:'start',run:apiRun});
  await settle();
  assert.equal(receipt({key:'pending-api',action:'cancel'}).result.reason,'delivery-unknown',
    'Cancelling an in-flight API call cannot claim it was never submitted');
  receipt({key:'pending-api',action:'start',run:apiRun});
  assert.equal(apiCalls,1);
  finishApi(); await settle();
  assert.equal(receipt({key:'pending-api'}).result.ok,true,'A late acceptance resolves the same receipt');
  receipt({key:'failed-api',action:'start',run:control=>{
    control.onSubmissionStarted();
    throw Error('Lost response after dispatch');
  }});
  await settle();
  assert.equal(receipt({key:'failed-api'}).result.reason,'delivery-unknown');
  receipt({key:'rejected-api',action:'start',run:control=>{
    control.onSubmissionStarted();
    return {ok:false,reason:'native-dialog-open'};
  }});
  await settle();
  assert.equal(receipt({key:'rejected-api',action:'cancel'}).result.reason,'native-dialog-open',
    'A completed explicit API rejection retains its definite result');
  console.log('ChatGPT send receipt checks passed: dropped response, reconnect, single submission, delayed cleanup, cancellation, expiry, renderer error, reload, ambiguous API cancellation, late identity, read-only reconciliation and monotonic owner binding.');
})().catch(error => { console.error(error); process.exitCode = 1; });
