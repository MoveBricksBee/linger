// Inspect the installed input fix through the page CDP socket. No draft edits
// or chat sends. --exit requests graceful shutdown for an authorized update.
'use strict';
const assert=require('node:assert/strict'),crypto=require('node:crypto'),fs=require('node:fs'),path=require('node:path');
const digest=text=>crypto.createHash('sha256').update(text).digest('hex');
(async()=>{
 const port=process.env.LINGER_CDP_PORT||'9336';
 let tabs;
 try{tabs=await(await fetch('http://127.0.0.1:'+port+'/json/list',{signal:AbortSignal.timeout(2000)})).json();}
 catch{
  // WebView2 can stall /json/list while the browser CDP socket remains ready.
  const version=await(await fetch('http://127.0.0.1:'+port+'/json/version',{signal:AbortSignal.timeout(3000)})).json();
  const targetInfos=await new Promise((resolve,reject)=>{
   const probe=new WebSocket(version.webSocketDebuggerUrl);
   const timer=setTimeout(()=>{probe.close();reject(Error('Target discovery timeout'));},5000);
   probe.onopen=()=>probe.send(JSON.stringify({id:1,method:'Target.getTargets'}));
   probe.onmessage=event=>{const msg=JSON.parse(event.data);if(msg.id!==1)return;clearTimeout(timer);probe.close();
    if(msg.error)reject(Error(msg.error.message));else resolve(msg.result.targetInfos);};
   probe.onerror=()=>{clearTimeout(timer);reject(Error('Target discovery socket error'));};
  });
  tabs=targetInfos.map(row=>({...row,webSocketDebuggerUrl:'ws://127.0.0.1:'+port+'/devtools/page/'+row.targetId}));
 }
 const target=tabs.find(tab=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(tab.url));
 assert.ok(target,'Linger main WebView');
 const socket=new WebSocket(target.webSocketDebuggerUrl),pending=new Map();let seq=0;
 const opened=new Promise((resolve,reject)=>{
  const timer=setTimeout(()=>reject(Error('CDP socket open timeout')),5000);
  socket.addEventListener('open',()=>{clearTimeout(timer);resolve();},{once:true});
  socket.addEventListener('error',()=>{clearTimeout(timer);reject(Error('CDP socket error'));},{once:true});
 });
 socket.addEventListener('message',event=>{
  const msg=JSON.parse(event.data),item=pending.get(msg.id);if(!item)return;
  pending.delete(msg.id);clearTimeout(item.timer);
  if(msg.error)item.reject(Error(msg.error.message));else item.resolve(msg.result);
 });
 socket.addEventListener('close',()=>{for(const item of pending.values()){clearTimeout(item.timer);item.reject(Error('CDP socket closed'));}pending.clear();});
 const call=(method,params={})=>new Promise((resolve,reject)=>{
  const id=++seq,timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timed out'));},10000);
  pending.set(id,{resolve,reject,timer});socket.send(JSON.stringify({id,method,params}));
 });
 const evaluate=async expression=>{
  const result=await call('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true,includeCommandLineAPI:true});
  if(result.exceptionDetails)throw Error(result.exceptionDetails.text);
  return result.result.value;
 };
 try{
  await opened;
  if(process.argv.includes('--exit')){
   await evaluate("window.__TAURI_INTERNALS__.invoke('linger_force_exit',{payload:{}})").catch(error=>{
    if(!/closed/.test(error.message))throw error;
   });
   console.log('Graceful Linger shutdown requested');return;
  }
  const source=await evaluate("fetch('/assets/AppShell-BD2qs8dX.js').then(r=>{if(!r.ok)throw Error('asset HTTP '+r.status);return r.text()})");
  if(process.argv.includes('--capture-source'))fs.writeFileSync(path.resolve(__dirname,'../.linger-recon/desktop-input-running-AppShell.js'),source);
  const ui=await evaluate(`(()=>{const editor=document.querySelector('.linger-ui-composer__editable');return {
    ready:document.readyState,editorPresent:!!editor,compositionListeners:editor?Object.keys(getEventListeners(editor)).filter(k=>k.startsWith('composition')):[],
    pageErrors:document.querySelector('#app')?.childElementCount===0};})()`);
  const result={sha256:digest(source),imeGuard:source.includes('function lingerInputIsComposing(ev)'),
    localDraftCache:source.includes('let lingerEditorDraft = null;'),...ui};
  if(process.argv.includes('--verify')){
   const metadata=JSON.parse(fs.readFileSync(path.resolve(__dirname,'../.linger-recon/desktop-input-build.json'),'utf8').replace(/^\uFEFF/,''));
   const expected=metadata.verifiedRuntimeSha256||metadata.assets.find(asset=>asset.path==='frontend/assets/AppShell-BD2qs8dX.js').sha256;
   assert.equal(result.sha256,expected,'Running executable embeds the verified input fix');
   assert.equal(result.imeGuard,true);assert.equal(result.localDraftCache,true);
   assert.equal(result.ready,'complete');assert.equal(result.pageErrors,false);
   if(result.editorPresent)assert.deepEqual(result.compositionListeners.sort(),['compositionend','compositionstart']);
   result.verified=true;
  }
  const output=JSON.stringify(result,null,2);
  if(process.argv.includes('--verify'))fs.writeFileSync(path.resolve(__dirname,'../.linger-recon/desktop-input-runtime.json'),output+'\n');
  console.log(output);
 }finally{socket.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
