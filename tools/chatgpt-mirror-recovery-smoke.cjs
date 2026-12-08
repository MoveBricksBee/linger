'use strict';
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),assert=require('node:assert/strict');
const context=vm.createContext({clearTimeout,setTimeout:(fn,ms)=>setTimeout(fn,ms>=10000?20:ms)});
vm.runInContext(fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-chatgpt-mirror.js'),'utf8'),context);
const api=context.lingerChatgptMirror;
const wait=async test=>{const end=Date.now()+4000;while(!test()){if(Date.now()>end)throw Error('Recovery deadline');await new Promise(r=>setTimeout(r,5));}};
const step=n=>({bubbleId:'codex-item-'+n,kind:'text',label:'回复',detail:'preview '+n,sequence:n,revision:'r'+n,
  facet:{type:'chatgpt',activity:'text'}});

async function checkWakeDuringPoll() {
  const feed = { openId: { value: 'wake-race' } };
  const snapshot = { composerId: feed.openId.value, steps: [] };
  const rows = [1, 2, 3].map(n => ({ ...step(n), kind: 'tool', revision: undefined }));
  const queries = [], counts = [];
  let latest, releaseDelta;
  const pack = (steps, cursor, totalSteps) => ({ steps, cursor, totalSteps, sourceGeneration: 'one' });
  api.completeFeed(feed, snapshot, async query => {
    queries.push(query);
    if (queries.length === 1) return pack(rows.slice(0, 2), 2, 2);
    if (queries.length === 2) return new Promise(resolve => { releaseDelta = resolve; });
    if (queries.length === 3) return pack([], 2, 3);
    if (queries.length === 4) return pack(rows.slice(0, 1), 1, 3);
    if (queries.length === 5) return pack(rows.slice(1), 3, 3);
    return pack([], 3, 3);
  }, value => { latest = value; counts.push(value.steps.length); });
  try {
    await wait(() => releaseDelta);
    assert.equal(latest.steps.length, 2, 'Rows without optional revisions remain visible');
    feed.chatgptComplete.wake();
    feed.chatgptComplete.wake();
    assert.equal(queries.length, 2, 'Connection events cannot start concurrent reads');
    releaseDelta(pack(rows.slice(2), 3, 3));
    await wait(() => latest.completeness.error);
    assert.equal(queries[2].since, 3, 'A wake preserves the cursor of the in-flight delta');
    assert.equal(latest.steps.length, 3, 'An invalid cursor keeps the last verified history');
    await wait(() => queries.length >= 5 && !latest.completeness.loading && !latest.completeness.error);
    assert.equal(queries[3].since, 0, 'An invalid cursor automatically schedules full recovery');
    assert.ok(counts.every(count => count >= 2), 'Partial repair pages cannot replace verified history');
  } finally {
    feed.openId.value = '';
    clearTimeout(feed.chatgptComplete.timer);
  }
}

(async()=>{
  const feed={openId:{value:'recovery'}},snapshot={composerId:'recovery',steps:[]};
  let latest,mode='ok',cursor=1,rows=[step(1)];
  const transport=async q=>{
    if(q.kind==='native'){
      if(mode==='native-hang')return new Promise(()=>{});
      return {steps:rows.map(s=>({...s})),cursor,totalSteps:rows.length,sourceGeneration:'one'};
    }
    if(mode==='body-hang')return new Promise(()=>{});
    const text='full '+q.bubbleId;
    return {text,nextOffset:text.length,totalChars:text.length,revision:rows.find(s=>s.bubbleId===q.bubbleId).revision,done:true};
  };
  api.completeFeed(feed,snapshot,transport,value=>{latest=value;});
  try {
    await wait(()=>latest&&!latest.completeness.loading&&!feed.chatgptComplete.busy);
    mode='body-hang';cursor++;rows.push(step(2));feed.chatgptComplete.wake();
    assert.equal(latest.steps.length,1,'A connection event preserves the verified feed until new rows arrive');
    await wait(()=>latest.steps.length===2&&!!latest.completeness.error&&!feed.chatgptComplete.busy);
    assert.equal(latest.completeness.loading,false,'A hung body exits loading with a retryable error');
    assert.equal(feed.chatgptComplete.cursor,2,'A body failure does not roll back the native index');
    cursor++;rows.push(step(3));feed.chatgptComplete.wake();
    await wait(()=>latest.steps.length===3&&!!latest.completeness.error&&!feed.chatgptComplete.busy);
    assert.equal(feed.chatgptComplete.cursor,3,'New records continue arriving despite the bad body');
    mode='native-hang';feed.chatgptComplete.wake();
    await wait(()=>!!latest.completeness.error.includes('镜像读取超时')&&!feed.chatgptComplete.busy);
    assert.equal(latest.steps.length,3,'An unresponsive native transport retains verified history');
    assert.equal(latest.completeness.loading,false);
    mode='ok';
    await wait(()=>!latest.completeness.loading&&!latest.completeness.error&&!feed.chatgptComplete.busy);
    assert.ok(latest.steps.every(s=>s.detail==='full '+s.bubbleId),'Retry hydrates every missing body');
  } finally {feed.openId.value='';clearTimeout(feed.chatgptComplete.timer);}
  await checkWakeDuringPoll();
  console.log('PASS: hung reads recover in the background, connection events coalesce during a delta, and automatic full repair keeps verified history.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
