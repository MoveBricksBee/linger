// Native CDP inspection without target discovery, viewport emulation or replacing
// Tauri's immutable invoke function. No chat sends, template saves or runs.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const hash = text => crypto.createHash('sha256').update(text).digest('hex');
async function connect(url) {
  const socket = new WebSocket(url), pending = new Map();let seq = 0;
  socket.addEventListener('message', event => {const message=JSON.parse(event.data), item=pending.get(message.id);if(!item)return;pending.delete(message.id);clearTimeout(item.timer);if(message.error)item.reject(Error(message.error.message));else item.resolve(message.result);});
  await new Promise((resolve,reject)=>{const timer=setTimeout(()=>reject(Error('CDP socket timeout')),5000);socket.addEventListener('open',()=>{clearTimeout(timer);resolve();},{once:true});socket.addEventListener('error',()=>{clearTimeout(timer);reject(Error('CDP socket error'));},{once:true});});
  return {close:()=>socket.close(),call:(method,params={})=>new Promise((resolve,reject)=>{const id=++seq;const timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timed out'));},20000);pending.set(id,{resolve,reject,timer});socket.send(JSON.stringify({id,method,params}));})};
}
(async()=>{
  const port=process.argv[2]||'9336';
  const version=await(await fetch('http://127.0.0.1:'+port+'/json/version',{signal:AbortSignal.timeout(5000)})).json();
  let browser, page;
  try {
    browser=await connect(version.webSocketDebuggerUrl);
    const targets=await browser.call('Target.getTargets');
    const target=targets.targetInfos.find(t=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(t.url));assert.ok(target,'Native Linger page');
    browser.close();browser=null;
    page=await connect('ws://127.0.0.1:'+port+'/devtools/page/'+target.targetId);
    const evaluated=await page.call('Runtime.evaluate',{awaitPromise:true,returnByValue:true,expression:String.raw`(async()=>{
      if(!window.lingerWorkflows||lingerWorkflows.state.open||lingerWorkflows.state.catalog)throw Error('A fresh, closed workflow editor is required');
      const source=await(await fetch('/assets/linger-workflows.js')).text();
      const probe={started:performance.now()};
      const waitFor=condition=>new Promise((resolve,reject)=>{const deadline=performance.now()+8000;const poll=()=>{if(condition())resolve();else if(performance.now()>deadline)reject(Error('Workflow content did not load'));else setTimeout(poll,10);};poll();});
      const observer=new MutationObserver(()=>{
        if(probe.editorMs==null&&document.querySelector('#linger-workflows:not([hidden]) .wf-step'))probe.editorMs=Math.round(performance.now()-probe.started);
        if(probe.sessionStarted!=null&&probe.sessionMs==null&&document.querySelector('.wf-menu [role="option"]'))probe.sessionMs=Math.round(performance.now()-probe.sessionStarted);
      });
      observer.observe(document.getElementById('linger-workflows'),{childList:true,subtree:true});
      try {
        document.getElementById('workflow-launch').click();
        const immediate={visible:!document.getElementById('linger-workflows').hidden,status:document.querySelector('.wf-body [role="status"]')?.textContent};
        await waitFor(()=>probe.editorMs!=null&&!lingerWorkflows.state.loading);
        const sessionsBeforePicker=lingerWorkflows.state.sessions.length;
        probe.sessionStarted=performance.now();
        [...document.querySelector('.wf-step').querySelectorAll('button')].find(n=>n.getAttribute('aria-label')?.startsWith('会话：')).click();
        await waitFor(()=>probe.sessionMs!=null);
        const result={source,immediate,editorMs:probe.editorMs,sessionMenuMs:probe.sessionMs,sessionsBeforePicker,
          sessions:{count:lingerWorkflows.state.sessions.length,bytes:new TextEncoder().encode(JSON.stringify(lingerWorkflows.state.sessions)).length,keys:[...new Set(lingerWorkflows.state.sessions.flatMap(row=>Object.keys(row)))].sort()}};
        return result;
      }finally{observer.disconnect();if(lingerWorkflows.state.open)lingerWorkflows.close();}
    })()`});
    if(evaluated.exceptionDetails)throw Error(evaluated.exceptionDetails.exception?.description||evaluated.exceptionDetails.text);
    const result=evaluated.result.value;
    assert.equal(hash(result.source),hash(fs.readFileSync(path.resolve(__dirname,'../frontend/assets/linger-workflows.js'),'utf8')),'Installed code matches tested source');delete result.source;
    assert.equal(result.immediate.visible,true);assert.match(result.immediate.status,/正在加载工作流/);
    assert.equal(result.sessionsBeforePicker,0,'Initial display does not load session choices');assert.deepEqual(result.sessions.keys,['id','title']);
    const report={ok:true,...result,runtimeSourceMatches:true,promptsSent:0};
    const output=path.resolve(__dirname,'../.linger-recon');fs.mkdirSync(output,{recursive:true});fs.writeFileSync(path.join(output,'workflow-loading-live.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
  }finally{page?.close();browser?.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
