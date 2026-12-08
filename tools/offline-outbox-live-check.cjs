// Read-only check of the deployed native WebView. No submits, navigation,
// viewport changes, queue edits, model calls or stopped turns.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { mainPage } = require('./desktop-cdp.cjs');
const port = process.argv[2] || '9336';
const sessionId = process.argv[3] || 'chatgpt-draft-45632-1793066158185-1';
const text = process.argv[4] || 'review一下代码确保功能都是正常可用并且没有bug';
const output = path.resolve(__dirname, '../.linger-recon/offline-send-loop-20261027');
(async () => {
  const page = await mainPage(port);
  try {
    const read = () => page.evaluate(`(async()=>{
      const state = await __TAURI_INTERNALS__.invoke('get_state');
      const store = (await import('/assets/sessionStore-CmvC1bsE.js')).t();
      const id = ${JSON.stringify(sessionId)}, text = ${JSON.stringify(text)};
      const session = state.sessions.find(row=>row.id===id);
      const queue = (store.outbox_by_session[id]||[]).filter(row=>(row.draft||'').trim()===text);
      const asset = await (await fetch('/assets/linger-outbox-dispatch.js')).text();
      return {sessionFound:!!session,acceptedCopies:session?.messages.filter(m=>m.role==='user'&&m.body.trim()===text).length,
        queue:queue.map(row=>({key:row._key,deliveryUnknown:!!row.deliveryUnknown,legacy:!!row.legacyDeliveryUnverified,
          paused:!!row.sendError,sending:!!row._lingerSending})),asset,
        currentSessionId:state.activeSessionId,viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio}};
    })()`);
    let before;
    for(let attempt=0;attempt<30;attempt++) {
      try { before=await read();break; } catch(error) { if(attempt===29)throw error;await new Promise(resolve=>setTimeout(resolve,300)); }
    }
    const expected = fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-outbox-dispatch.js'),'utf8');
    assert.equal(before.asset,expected,'Native WebView loads the exact fixed dispatcher');
    assert.equal(before.sessionFound,true,'Original conversation survives deployment');
    assert.ok(before.queue.every(row=>!row.sending&&(row.deliveryUnknown||row.paused)), 'Old pending intent is paused for verification');
    await new Promise(resolve=>setTimeout(resolve,5000));
    const after=await read();
    assert.equal(after.acceptedCopies,before.acceptedCopies,'No second user bubble appeared');
    assert.ok(after.queue.every(row=>!row.sending&&(row.deliveryUnknown||row.paused)),'Old pending intent did not enter the send loop');
    delete before.asset;delete after.asset;
    const report={passed:true,before,after,modelPromptsSent:0,queueMutations:0,viewportChanges:0};
    fs.mkdirSync(output,{recursive:true});fs.writeFileSync(path.join(output,'runtime-verification.json'),JSON.stringify(report,null,2));
    console.log(JSON.stringify(report));
  } finally {page.close();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
