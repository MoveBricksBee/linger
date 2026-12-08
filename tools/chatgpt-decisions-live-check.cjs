// Read-only verification of the installed runtime. No approval is submitted.
const fs = require('node:fs'), path = require('node:path'), assert = require('node:assert/strict');
const { evaluate } = require('./chatgpt-desktop-probe.cjs');
(async () => {
  const dir = path.join(process.env.APPDATA,'com.linger.app');
  const settings = JSON.parse(fs.readFileSync(path.join(dir,'settings.json'),'utf8'));
  const persisted = JSON.parse(fs.readFileSync(path.join(dir,'sessions.json'),'utf8'));
  const sessions = persisted.sessions.filter(s => s.platform === 'chatgpt' && s.chatgptThreadId);
  assert.ok(sessions.length,'Existing ChatGPT bindings available');
  const ui = fs.readFileSync(path.join(__dirname,'../src-tauri/src/platforms/chatgpt_decisions_ui.js'),'utf8');
  const snapshot = await evaluate(`(${ui})(${JSON.stringify({threadIds:sessions.map(s=>s.chatgptThreadId)})})`);
  const ready = await evaluate(`(async()=>{const c=await window.__lingerChatgptDecisionContext;return {manager:!!c.manager,scope:!!c.scope,submit:typeof c.submit==='function'}})()`);
  assert.deepEqual(ready,{manager:true,scope:true,submit:true});
  const base='http://127.0.0.1:'+settings.mobileSyncPort;
  const auth='k='+encodeURIComponent(settings.mobileSyncToken);
  const state=await(await fetch(base+'/api/state?'+auth)).json();
  const bound=sessions.find(s=>state.sessions.some(row=>row.id===s.id));assert.ok(bound);
  const view=await(await fetch(base+'/api/state?'+auth+'&view='+encodeURIComponent(bound.id))).json();
  assert.ok(Object.hasOwn(view.composerLive||{},bound.id),'Installed runtime publishes native decisions by exact session ID');
  for(const session of sessions.filter(s=>Object.hasOwn(state.composerLive||{},s.id))){
    const expected=snapshot.threads.find(t=>t.id===session.chatgptThreadId)?.decision||null;
    assert.equal(state.composerLive[session.id].pendingDecision?.bubbleId||null,expected?.bubbleId||null);
  }
  assert.ok((await(await fetch(base+'/app.js')).text()).includes("api('/api/decision'"));
  assert.ok((await(await fetch(base+'/')).text()).includes('id="decision-card"'));
  const options={method:'POST',headers:{'content-type':'application/json'},body:'{}'};
  assert.equal((await fetch(base+'/api/decision',options)).status,401);
  assert.equal((await fetch(base+'/api/decision?'+auth,options)).status,400);
  console.log(JSON.stringify({ok:true,bindings:sessions.length,pending:snapshot.threads.filter(t=>t.decision).length,asyncReady:ready.submit,promptsSent:0,decisionsSubmitted:0}));
})().catch(error=>{console.error(error.message);process.exitCode=1});
