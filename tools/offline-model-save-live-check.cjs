// Verify installed IPC with a disposable local draft. Never sends a prompt.
'use strict';
const assert = require('node:assert/strict');
const path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
(async () => {
  const browser = await puppeteer.connect({browserURL:'http://127.0.0.1:'+(process.argv[2]||9336), defaultViewport:null});
  try {
    let page;
    for (const candidate of await browser.pages()) {
      if (!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(candidate.url())) continue;
      const port = await candidate.evaluate(async()=> (await window.__TAURI_INTERNALS__.invoke('get_state')).bridgePort);
      if (String(port) === process.argv[3]) { page = candidate; break; }
    }
    assert.ok(page, 'Select the intended backend by bridgePort');
    const result = await page.evaluate(async () => {
      const invoke = (cmd, args={}) => window.__TAURI_INTERNALS__.invoke(cmd,args);
      const before = await invoke('get_state');
      let id;
      try {
        const catalog = await invoke('linger_compose_catalog',{engine:'chatgpt',transport:'desktop'});
        const row = catalog.models.find(row=>row.id && row.id!=='default');
        if (!row) throw Error('No available model');
        const effort = (row.efforts?.find(e=>e.default)||row.efforts?.[0])?.id || '';
        const created = await invoke('linger_create_chatgpt_desktop_session',{
          cwd:'C:/lcc/workspace/empty/linger',transport:'desktop'});
        id = created.sessionId;
        const start = performance.now();
        const saved = await invoke('linger_set_session_model',{sessionId:id,model:row.id,effort,
          modelParams:[],maxMode:false,deferApply:true});
        const elapsedMs = Math.round(performance.now()-start);
        const state = await invoke('get_state');
        const session = state.sessions.find(s=>s.id===id);
        return {saved:saved.ok===true,pending:saved.pending,applied:saved.applied,
          reason:saved.pendingReason,persisted:session?.preferredModel===saved.model,
          elapsedMs,bridgePort:state.bridgePort,promptsSent:0};
      } finally {
        if (id) await invoke('delete_session',{id});
        if (before.activeSessionId) await invoke('set_active_session',{id:before.activeSessionId});
      }
    });
    assert.equal(result.saved,true);
    assert.equal(result.pending,true);
    assert.equal(result.applied,false);
    assert.equal(result.persisted,true);
    assert.equal(result.reason,'session-offline');
    console.log(JSON.stringify(result));
  } finally { browser.disconnect(); }
})().catch(error=>{console.error(error);process.exitCode=1;});
