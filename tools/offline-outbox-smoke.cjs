// Exercise the shipped queue dispatcher, with real async receipt races and a
// fake clock. No desktop connection or model submission is used.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');
const source = fs.readFileSync(path.join(__dirname, '../frontend/assets/linger-outbox-dispatch.js'), 'utf8');
const shell = fs.readFileSync(path.join(__dirname, '../frontend/assets/AppShell-BD2qs8dX.js'), 'utf8');
function fixture(run, read = () => ({ok:false,deliveryUnknown:true})) {
  let now = 1000;
  const timers = [], calls = [], reads = [], saved = [];
  const api = vm.runInNewContext(source.replaceAll('export ', '') + '\n({lingerAdvanceQueuedSend,lingerDedicatedOutbox,lingerDispatchQueuedSend,lingerRestartQueuedSend})', {
    Date: { now: () => now }, setTimeout: (fn, ms) => { timers.push({fn, ms}); if(ms===0)setImmediate(fn); return timers.length; },
    clearTimeout: id => { if (timers[id-1]) timers[id-1].cancelled = true; },
  });
  const id = 'chatgpt-offline', head = {_key:'ob-1', type:'text', draft:'review this', deliveryId:'stable-intent'};
  const store = { sessions:[{id, platform:'chatgpt'}], outbox_by_session:{[id]:[head]},
    persistOutbox() { saved.push(JSON.parse(JSON.stringify(this.outbox_by_session))); return true; },
    removeOutboxItem(id, key) { this.outbox_by_session[id] = this.outbox_by_session[id].filter(item => item._key !== key); },
    isOutboxHeadEditing(id) { return !!this.outbox_by_session[id][0]?.deliveryUnknown || !!this.outbox_by_session[id][0]?.sendError; },
    async submitReply(...args) { calls.push(args); return run(...args); },
    async replyDeliveryStatus(...args) { reads.push(args); return read(...args); },
  };
  const send = explicit => api.lingerDispatchQueuedSend(store,id,()=>send(),explicit);
  return {api,id,head,store,send,calls,reads,saved,timers,advance(ms) { now+=ms; }};
}

test('a disconnected client pauses after one failure and preserves the same intent for explicit retry', async () => {
  let online = false;
  const f = fixture(() => { if (!online) throw Error('desktop offline'); return true; });
  assert.equal(await f.send(), false);
  for (let i=0;i<20;i++) { f.advance(5000); await f.send(); }
  assert.equal(f.calls.length, 1);
  assert.equal(f.timers.length, 0);
  assert.equal(f.head.sendError, 'desktop offline');
  assert.equal(f.store.outbox_by_session[f.id][0], f.head);
  online=true; assert.equal(await f.send(true), true);
  assert.equal(f.calls.length,2);
  assert.equal(f.calls[1][2],f.calls[0][2]);
  assert.equal(f.store.outbox_by_session[f.id].length,0);
});

test('checking a definitely failed head never submits or silently resumes it', async () => {
  const f = fixture(() => true);
  f.head.sendError = 'model picker not ready';
  assert.equal(await f.api.lingerDispatchQueuedSend(f.store, f.id, null, true, true), false);
  assert.equal(f.calls.length, 0);
  assert.equal(f.reads.length, 1);
  assert.equal(f.head.deliveryUnknown, false);
  assert.equal(f.head.sendError, 'model picker not ready');
  assert.equal(await f.send(), false);
  assert.equal(f.calls.length, 0);
  assert.equal(await f.send(true), true);
  assert.equal(f.calls.length, 1);
});

test('a status check consumes a late accepted receipt without resending failed text', async () => {
  const f = fixture(() => { throw Error('must not submit'); }, () => ({ok:true,accepted:true}));
  f.head.sendError = 'model picker not ready';
  assert.equal(await f.api.lingerDispatchQueuedSend(f.store, f.id, null, true, true), true);
  assert.equal(f.calls.length, 0);
  assert.equal(f.store.outbox_by_session[f.id].length, 0);
});

test('busy is paced and never dequeues or rotates the head', async () => {
  const f=fixture(()=>false), second={_key:'ob-2',type:'text',draft:'next'};
  f.store.outbox_by_session[f.id].push(second);
  await f.send();
  for(let i=0;i<20;i++) await f.send();
  assert.equal(f.calls.length,1);
  assert.equal(f.timers.length,1);
  assert.equal(f.timers[0].ms,4000);
  assert.equal(f.store.outbox_by_session[f.id][0],f.head);
  assert.equal(f.store.outbox_by_session[f.id][1],second);
  f.advance(4000); await f.timers[0].fn();
  assert.equal(f.calls.length,2);
  assert.equal(new Set(f.calls.map(args=>args[2])).size,1);
});

test('concurrent wakeups reserve one visible head until acknowledgement', async () => {
  let accept;
  const f=fixture(()=>new Promise(resolve=>{accept=resolve;}));
  const pending=f.send();
  assert.equal(f.store.outbox_by_session[f.id][0],f.head);
  assert.equal(f.saved[0][f.id][0].deliveryUnknown,true,'reload during IPC requires reconciliation');
  await Promise.all([f.send(),f.send(),f.send(true)]);
  assert.equal(f.calls.length,1);
  f.store.outbox_by_session[f.id].push({_key:'ob-2',type:'text',draft:'next'});
  accept(true);assert.equal(await pending,true);
  assert.equal(f.store.outbox_by_session[f.id][0]._key,'ob-2');
});

test('cancel during a successful send never advances the following head', async () => {
  let accept;
  const f=fixture(()=>new Promise(resolve=>{accept=resolve;}));
  f.store.submitReplyPayload=()=>assert.fail('the captured head has already been sent');
  const pending=f.send();
  f.store.outbox_by_session[f.id].push({_key:'ob-2',type:'text',draft:'next',deliveryId:'next-intent'});
  const cancel=f.api.lingerAdvanceQueuedSend(f.store,f.id,f.head,'previous-user',()=>f.send());
  accept(true);
  assert.equal(await pending,true);
  assert.equal(await cancel,false);
  assert.equal(f.store.outbox_by_session[f.id][0].deliveryId,'next-intent');
});

test('cancel during an ambiguous send retains the original head for receipt checking', async () => {
  let reject;
  const f=fixture(()=>new Promise((_,fail)=>{reject=fail;}));
  f.store.submitReplyPayload=()=>assert.fail('an unconfirmed intent cannot be sent again');
  const pending=f.send();
  const cancel=f.api.lingerAdvanceQueuedSend(f.store,f.id,f.head,'previous-user',()=>f.send());
  reject(Error('[delivery_unknown] missing acknowledgement'));
  assert.equal(await pending,false);
  assert.equal(await cancel,false);
  assert.equal(f.store.outbox_by_session[f.id][0],f.head);
  assert.equal(f.head.deliveryUnknown,true);
});

test('a ready wait bypasses busy backoff immediately, with the original ID', async () => {
  let ready = false;
  const f=fixture(()=>ready);
  f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
  await f.send();
  ready=true;
  f.store.session_runtime_statuses[f.id]={status:'waitingUser'};
  f.store.session_queue_counts={[f.id]:1};
  f.store.session_fronts={[f.id]:{requestId:'new-wait',parked:false}};
  assert.equal(await f.send(),true,'no clock advance or timer is needed');
  assert.equal(f.calls.length,2);
  assert.equal(new Set(f.calls.map(args=>args[2])).size,1);
  assert.equal(f.timers[0].cancelled,true);
});

test('completion to idle bypasses backoff once, unrelated idle pushes remain paced', async () => {
  const f=fixture(()=>false);
  f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
  await f.send();
  f.store.session_runtime_statuses={};
  await f.send();
  for(let i=0;i<20;i++) await f.send();
  assert.equal(f.calls.length,2);
  assert.equal(f.store.outbox_by_session[f.id][0],f.head);
});

test('readiness arriving during rejected IPC is not lost behind the reservation', async () => {
  let rejectBusy;
  const f=fixture(()=>f.calls.length===1?new Promise(resolve=>{rejectBusy=resolve;}):true);
  f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
  const pending=f.send();
  f.store.session_runtime_statuses={};
  assert.equal(await f.send(),false);
  rejectBusy(false);await pending;
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(f.calls.length,2);
  assert.equal(f.store.outbox_by_session[f.id].length,0);
});

test('the shell flush releases its reservation before the deferred readiness wake', async () => {
  let finish;
  const f=fixture(()=>f.calls.length===1?new Promise(resolve=>{finish=resolve;}):true);
  const start=shell.indexOf('async function lingerFlushGrokWaitOutbox(store) {');
  const end=shell.indexOf('\nfunction lingerSessionMatchesClientEngine',start);
  const flush=new Function('lingerDispatchQueuedSend', 'lingerSessionIsGrok', 'lingerSessionIsChatgpt', 'lingerSessionIsAcpCli', 'lingerSessionIsAntigravity',
    'var lingerGrokOutboxBusy={};'+shell.slice(start,end)+';return lingerFlushGrokWaitOutbox;')(
      f.api.lingerDispatchQueuedSend,()=>false,()=>true,()=>false,()=>false);
  f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
  const pending=flush(f.store);
  f.store.session_runtime_statuses={};
  await flush(f.store);
  finish(false);await pending;
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(f.calls.length,2);
  assert.equal(f.store.outbox_by_session[f.id].length,0);
});

test('ready events do not release unknown, errored or edited heads', async () => {
  for(const blocked of ['deliveryUnknown','sendError','editing']){
    const f=fixture(()=>false);
    f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
    await f.send();f.store.session_runtime_statuses={};
    if(blocked==='editing')f.store.isOutboxHeadEditing=()=>true;
    else f.head[blocked]=blocked==='sendError'?'delivery failed':true;
    await f.send();assert.equal(f.calls.length,1,blocked);
  }
});

test('ambiguous receipts stop automation even when a later attempt reports busy', async () => {
  let unknown=true;
  const f=fixture(()=>{if(unknown)throw '[delivery_unknown] lost ACK';return false;});
  await f.send();f.advance(100000);await f.send();assert.equal(f.calls.length,1);
  unknown=false;await f.send(true);
  assert.equal(f.head.deliveryUnknown,true);
  assert.equal(f.timers.length,0);
  await f.send();assert.equal(f.calls.length,1);assert.equal(f.reads.length,1);
});

test('checking an unknown receipt is read-only for every direct client', async () => {
  for(const platform of ['chatgpt','grok','grok-bot','claude','kiro','antigravity']) {
    const f=fixture(()=>{throw Error('a status check must never submit text');});
    f.store.sessions[0].platform=platform;f.head.deliveryUnknown=true;
    let reads=0;f.store.replyDeliveryStatus=async(session,id)=>{reads++;assert.equal(session,f.id);assert.equal(id,'stable-intent');return {ok:false,deliveryUnknown:true};};
    assert.equal(await f.send(true),false);
    assert.equal(f.calls.length,0,platform);assert.equal(reads,1,platform);
    assert.equal(f.head.deliveryUnknown,true);
  }
});

test('definite rejection unlocks an ordinary retry, missing or malformed status cannot replay', async () => {
  const f=fixture(()=>true,()=>({ok:false,deliveryRejected:true,error:'native refused'}));f.head.deliveryUnknown=true;
  await f.send(true);assert.equal(f.calls.length,0);assert.equal(f.head.deliveryUnknown,false);assert.equal(f.head.sendError,'native refused');
  assert.equal(await f.send(true),true);assert.equal(f.calls[0][2],'stable-intent');
  for(const receipt of [undefined,{}, {ok:true}, {ok:true,queued:true}]){
    const f=fixture(()=>{throw Error('unknown status is not permission to submit');},()=>receipt);f.head.deliveryUnknown=true;
    await f.send(true);assert.equal(f.calls.length,0);assert.equal(f.head.deliveryUnknown,true);
  }
});

test('a withdrawn in-flight item never returns or removes the following item', async () => {
  let finish;
  const f=fixture(()=>new Promise(resolve=>{finish=resolve;}));
  const pending=f.send();f.store.removeOutboxItem(f.id,f.head._key);
  f.store.outbox_by_session[f.id].push({_key:'ob-2',type:'text',draft:'next'});
  finish(false);await pending;
  assert.deepEqual(f.store.outbox_by_session[f.id].map(item=>item._key),['ob-2']);
});

test('only direct text sends bypass the generic wait consumer; restores keep their original handler', () => {
  const f=fixture(()=>true);
  assert.equal(f.api.lingerDedicatedOutbox(f.store,f.id),true);
  f.head.type='restore';assert.equal(f.api.lingerDedicatedOutbox(f.store,f.id),false);
  f.head.type='text';f.head.targetHandoff={};assert.equal(f.api.lingerDedicatedOutbox(f.store,f.id),false);
});

test('legacy queue entries without receipts remain paused even on explicit reconciliation', async () => {
  const f=fixture(()=>{throw Error('legacy delivery must be checked by the user');});
  f.head.legacyDeliveryUnverified=true;f.head.deliveryUnknown=true;
  await f.send();await f.send(true);
  assert.equal(f.calls.length,0);
  assert.equal(f.store.outbox_by_session[f.id][0],f.head);
});

test('confirmed unsent recovery replaces a stuck receipt once and preserves FIFO and images', async () => {
  const f=fixture((_id,_text,_images,delivery)=>{if(delivery==='stable-intent')throw Error('[delivery_unknown] old connection lost');return true;});
  const second={_key:'ob-2',type:'text',draft:'next'};
  f.head.deliveryUnknown=true;f.head.images=[{name:'evidence.png',data:'AA=='}];
  f.store.submitReplyPayload=f.store.submitReply;
  f.store.outbox_by_session[f.id].push(second);
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),true);
  assert.equal(f.calls.length,1);assert.equal(f.reads.length,1);
  assert.equal(f.reads[0][1],'stable-intent');
  assert.notEqual(f.calls[0][3],'stable-intent');
  assert.deepEqual(f.calls[0][2],f.head.images);
  assert.deepEqual(Array.from(f.head.replacedDeliveryIds),['stable-intent']);
  assert.equal(f.store.outbox_by_session[f.id][0],second);
  assert.ok(f.saved.some(s=>s[f.id][0].deliveryId!=='stable-intent'&&!s[f.id][0].deliveryUnknown),'replacement is saved before IPC');
});

test('a late accepted original receipt wins over a confirmed restart', async () => {
  const f=fixture(()=>{throw Error('accepted original must not be submitted again');},()=>({ok:true,accepted:true}));f.head.deliveryUnknown=true;
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),true);
  assert.equal(f.calls.length,0);assert.equal(f.reads.length,1);assert.equal(f.reads[0][1],'stable-intent');
  assert.equal(f.head.deliveryId,'stable-intent');assert.equal(f.head.replacedDeliveryIds,undefined);
  assert.equal(f.store.outbox_by_session[f.id].length,0);
});

test('only an uncertain text head may be explicitly replaced, including a checked legacy intent', async () => {
  for(const blocked of ['restore','handoff','accepted','not-unknown','sending','not-head']){
    const f=fixture(()=>true);f.head.deliveryUnknown=true;
    if(blocked==='restore')f.head.type='restore';
    if(blocked==='handoff')f.head.targetHandoff={};
    if(blocked==='accepted')f.head.deliveryAccepted=true;
    if(blocked==='not-unknown')f.head.deliveryUnknown=false;
    if(blocked==='sending')f.head._lingerSending=true;
    if(blocked==='not-head')f.store.outbox_by_session[f.id].unshift({_key:'earlier'});
    assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),false,blocked);
    assert.equal(f.calls.length,0,blocked);assert.equal(f.head.deliveryId,'stable-intent');
  }
  const f=fixture(()=>true);f.head.deliveryUnknown=true;f.head.legacyDeliveryUnverified=true;
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),true);
  assert.equal(f.calls.length,1);assert.notEqual(f.calls[0][2],'stable-intent');
});

test('confirmed restart persists a busy replacement and resumes with that new ID', async () => {
  let ready=false;
  const f=fixture((_id,_text,delivery)=>{if(delivery==='stable-intent')throw Error('[delivery_unknown] old');return ready;});
  f.head.deliveryUnknown=true;
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),false);
  const replacement=f.head.deliveryId;assert.notEqual(replacement,'stable-intent');
  assert.equal(f.head.deliveryUnknown,false);assert.equal(f.head.sendError,'');
  ready=true;f.advance(4000);assert.equal(await f.send(),true);
  assert.equal(f.calls[1][2],replacement);
});

test('a failed replacement save restores the original unknown intent without submitting it', async () => {
  const f=fixture(()=>{throw Error('[delivery_unknown] old');});f.head.deliveryUnknown=true;
  // Original reconciliation saves twice; only the replacement write fails.
  let writes=0;f.store.persistOutbox=()=>++writes!==3;
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),false);
  assert.equal(f.calls.length,0);assert.equal(f.head.deliveryId,'stable-intent');
  assert.equal(f.head.deliveryUnknown,true);assert.equal(f.head.replacedDeliveryIds,undefined);
  assert.match(f.head.storageError,/保存失败/);
});

test('a withdrawn or changed original cannot be replaced while reconciliation is pending', async () => {
  for(const change of ['withdraw','edit','images']){
    let reject;const f=fixture(()=>true,()=>new Promise((_r,j)=>{reject=j;}));f.head.deliveryUnknown=true;
    const pending=f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{});
    if(change==='withdraw')f.store.removeOutboxItem(f.id,f.head._key);
    if(change==='edit')f.head.draft='newer text';
    if(change==='images')f.head.images=[{name:'new.png'}];
    reject(Error('[delivery_unknown] old'));assert.equal(await pending,false);
    assert.equal(f.calls.length,0);assert.equal(f.reads.length,1);assert.equal(f.head.deliveryId,'stable-intent');
  }
});

test('concurrent confirmed restarts and a reload cannot create duplicate replacements', async () => {
  let reject;const f=fixture(()=>true,()=>new Promise((_r,j)=>{reject=j;}));f.head.deliveryUnknown=true;
  const pending=f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{});
  assert.equal(await f.api.lingerRestartQueuedSend(f.store,f.id,f.head,()=>{}),false);
  // Withdraw before completing so no replacement is attempted in this case.
  f.store.removeOutboxItem(f.id,f.head._key);reject(Error('[delivery_unknown] old'));await pending;
  assert.equal(f.calls.length,0);assert.equal(f.reads.length,1);assert.equal(f.head._lingerRestarting,undefined);
  const storeSource=fs.readFileSync(path.join(__dirname,'../frontend/assets/sessionStore-CmvC1bsE.js'),'utf8');
  const start=storeSource.indexOf('function lingerCopyDesktopOutboxItem('),end=storeSource.indexOf('\nfunction lingerParseDesktopOutbox(',start);
  const copy=vm.runInNewContext(storeSource.slice(start,end)+';lingerCopyDesktopOutboxItem');
  const restored=copy({...f.head,_lingerRestarting:true,_lingerRetryConfirmation:'confirmed',replacedDeliveryIds:['old']});
  assert.equal(restored._lingerRestarting,undefined);assert.equal(restored._lingerRetryConfirmation,undefined);
  assert.deepEqual(Array.from(restored.replacedDeliveryIds),['old']);
});

test('parked waits never start a native resend; another ready conversation still drains', async () => {
  const f=fixture(()=>true), marker='async function lingerFlushGrokWaitOutbox(store) {';
  const start=shell.indexOf(marker),end=shell.indexOf('\nfunction lingerSessionMatchesClientEngine',start);
  const flush=new Function('lingerDispatchQueuedSend', 'lingerSessionIsGrok', 'lingerSessionIsChatgpt', 'lingerSessionIsAcpCli', 'lingerSessionIsAntigravity',
    'var lingerGrokOutboxBusy={};'+shell.slice(start,end)+';return lingerFlushGrokWaitOutbox;')(
      f.api.lingerDispatchQueuedSend,()=>false,()=>true,()=>false,()=>false);
  f.store.session_fronts={[f.id]:{parked:true}};f.store.session_queue_counts={[f.id]:1};
  assert.equal(await flush(f.store),false);assert.equal(f.calls.length,0);
  f.store.session_fronts[f.id].parked=false;
  assert.equal(await flush(f.store),true);assert.equal(f.calls.length,1);
});

test('each direct client can send another session while one receipt is still in flight', async () => {
  for (const platform of ['chatgpt','grok','grok-bot','claude','kiro','antigravity']) {
    let finish;
    const f=fixture(id=>id==='target-'+platform ? true : new Promise(resolve=>{finish=resolve;}));
    const other='target-'+platform, head={_key:'independent',type:'text',draft:'independent prompt',deliveryId:'independent-intent'};
    f.store.sessions[0].platform=platform;
    f.store.sessions.push({id:other,platform});f.store.outbox_by_session[other]=[head];
    f.store.session_runtime_statuses={[f.id]:{status:'replying'}};
    const pending=f.send();
    try {
      assert.equal(await f.api.lingerDispatchQueuedSend(f.store,other,()=>{}),true,platform);
      assert.equal(f.calls.length,2,platform);
      assert.equal(f.calls[1][0],other);assert.equal(f.calls[1][2],'independent-intent');
      assert.equal(f.store.outbox_by_session[f.id][0],f.head,'source remains reserved');
      assert.equal(f.store.outbox_by_session[other].length,0);
    } finally { finish(true); await pending; }
  }
});

test('an earlier busy session cannot starve another client conversation in the shell flusher', async () => {
  for (const platform of ['chatgpt','grok','claude','kiro','antigravity']) {
    const f=fixture(id=>id==='independent'), marker='async function lingerFlushGrokWaitOutbox(store) {';
    f.store.sessions=[{id:f.id,platform},{id:'independent',platform}];
    f.store.outbox_by_session.independent=[{_key:'next',type:'text',draft:'second chat',deliveryId:'second-intent'}];
    // Grok needs its own ready MCP wait; every engine must ignore other chats' waits.
    f.store.session_queue_counts=platform==='grok'?{[f.id]:1,independent:1}:{};
    const start=shell.indexOf(marker),end=shell.indexOf('\nfunction lingerSessionMatchesClientEngine',start);
    const flush=new Function('lingerDispatchQueuedSend','lingerSessionIsGrok','lingerSessionIsChatgpt','lingerSessionIsAcpCli','lingerSessionIsAntigravity',
      'var lingerGrokOutboxBusy={};'+shell.slice(start,end)+';return lingerFlushGrokWaitOutbox;')(
        f.api.lingerDispatchQueuedSend,s=>s.platform==='grok',s=>s.platform==='chatgpt',s=>['claude','kiro'].includes(s.platform),s=>s.platform==='antigravity');
    assert.equal(await flush(f.store),true,platform);
    assert.deepEqual(f.calls.map(call=>call[0]),[f.id,'independent']);
    assert.equal(f.store.outbox_by_session[f.id][0],f.head);
    assert.equal(f.store.outbox_by_session.independent.length,0);
  }
});
