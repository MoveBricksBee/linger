// Bounded Chromium native trace plus content-free input timestamps.
'use strict';
const fs=require('node:fs'),path=require('node:path');
const stamp=new Date().toISOString().replace(/[:.]/g,'-');
const out=path.resolve(__dirname,'../.linger-recon/input-trace-'+stamp);
fs.mkdirSync(out,{recursive:true});
fs.writeFileSync(path.resolve(__dirname,'../.linger-recon/input-trace-active.json'),JSON.stringify({out}));
async function connect(url){
 const ws=new WebSocket(url),pending=new Map(),handlers=new Set();let seq=0;
 await new Promise((resolve,reject)=>{const t=setTimeout(()=>{ws.close();reject(Error('CDP open timeout'));},5000);
  ws.onopen=()=>{clearTimeout(t);resolve();};ws.onerror=()=>{clearTimeout(t);reject(Error('CDP socket error'));};});
 ws.onmessage=e=>{const m=JSON.parse(e.data);if(!m.id){for(const handler of handlers)handler(m);return;}
  const p=pending.get(m.id);if(!p)return;clearTimeout(p.timer);pending.delete(m.id);m.error?p.reject(Error(m.error.message)):p.resolve(m.result);};
 ws.onclose=()=>{for(const p of pending.values()){clearTimeout(p.timer);p.reject(Error('CDP closed'));}pending.clear();};
 return {close:()=>ws.close(),on:fn=>handlers.add(fn),call:(method,params={})=>new Promise((resolve,reject)=>{
  const id=++seq,timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timeout'));},30000);
  pending.set(id,{resolve,reject,timer});ws.send(JSON.stringify({id,method,params}));})};
}
function install(){
 window.__lingerNativeTrace?.remove();
 const events=[],tasks=[],timings=[],observers=[];
 const append=(list,item)=>{list.push(item);if(list.length>10000)list.shift();};
 const anchorPerfMs=performance.now();console.timeStamp('linger-native-trace-start');
 const handler=e=>{
  const editor=e.target?.closest?.('textarea,input,[contenteditable="true"]');if(!editor||editor.type==='password')return;
  const now=performance.now(),ts=e.timeStamp>performance.timeOrigin?e.timeStamp-performance.timeOrigin:e.timeStamp;
  const row={type:e.type,at:now,queueMs:Math.max(0,now-ts),composing:!!e.isComposing,
   inComposer:!!editor.closest('.linger-ui-composer'),trusted:e.isTrusted,hidden:document.hidden};
  append(events,row);requestAnimationFrame(()=>row.frameWaitMs=performance.now()-now);
 };
 const types=['keydown','beforeinput','input','compositionstart','compositionupdate','compositionend'];
 for(const type of types)document.addEventListener(type,handler,true);
 for(const type of ['longtask','event']){
  if(!PerformanceObserver.supportedEntryTypes.includes(type))continue;
  const observer=new PerformanceObserver(list=>{for(const e of list.getEntries()){
   if(e.startTime<anchorPerfMs)continue;
   if(type==='longtask')append(tasks,{at:e.startTime,ms:e.duration});
   else append(timings,{type:e.name,at:e.startTime,queueMs:e.processingStart-e.startTime,handlerMs:e.processingEnd-e.processingStart,totalMs:e.duration});
  }});observer.observe(type==='event'?{type,durationThreshold:16}:{type});observers.push(observer);
 }
 window.__lingerNativeTrace={report:()=>({anchorPerfMs,ended:performance.now(),events,tasks,timings,hidden:document.hidden}),
  remove(){for(const type of types)document.removeEventListener(type,handler,true);for(const o of observers)o.disconnect();delete window.__lingerNativeTrace;}};
 return {anchorPerfMs,started:true};
}
(async()=>{
 const port=process.env.LINGER_CDP_PORT||'9336';
 const version=await(await fetch('http://127.0.0.1:'+port+'/json/version',{signal:AbortSignal.timeout(5000)})).json();
 const browser=await connect(version.webSocketDebuggerUrl);let page,tracing=false,traceFile=null,eventCount=0,resolveComplete;
 const complete=new Promise(resolve=>resolveComplete=resolve);
 const onTrace=m=>{
  if(m.method==='Tracing.dataCollected'&&traceFile!==null){
   for(const event of m.params.value){fs.writeSync(traceFile,(eventCount?',':'')+JSON.stringify(event));eventCount++;}
  }
  if(m.method==='Tracing.tracingComplete')resolveComplete(m.params);
 };
 browser.on(onTrace);
 try{
  const target=(await browser.call('Target.getTargets')).targetInfos.find(t=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(t.url));
  if(!target)throw Error('Main Linger WebView missing');
  page=await connect('ws://127.0.0.1:'+port+'/devtools/page/'+target.targetId);
  page.on(onTrace);
  const evaluate=async expression=>{const r=await page.call('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true});if(r.exceptionDetails)throw Error(r.exceptionDetails.text);return r.result.value;};
  const frame=(await page.call('Page.getFrameTree')).frameTree.frame;
  traceFile=fs.openSync(path.join(out,'trace.json'),'w');fs.writeSync(traceFile,'{"traceEvents":[');
  await page.call('Tracing.start',{transferMode:'ReportEvents',traceConfig:{recordMode:'recordContinuously',traceBufferSizeInKb:16384,
   includedCategories:['toplevel','devtools.timeline','disabled-by-default-devtools.timeline','renderer.scheduler','sequence_manager','blink.user_timing','input','latencyInfo']}});
  tracing=true;
  const started=await evaluate('('+install.toString()+')()');
  fs.writeFileSync(path.join(out,'started.json'),JSON.stringify({target,frame,started,startedAt:new Date().toISOString(),maxSeconds:20},null,2));
  console.log(JSON.stringify({out,...started}));
  const deadline=Date.now()+20000;
  while(Date.now()<deadline&&!fs.existsSync(path.join(out,'stop')))await new Promise(resolve=>setTimeout(resolve,500));
  const input=await evaluate('window.__lingerNativeTrace.report()');
  fs.writeFileSync(path.join(out,'input.json'),JSON.stringify(input));
  await evaluate('window.__lingerNativeTrace.remove()');
  await page.call('Tracing.end');tracing=false;
  const timeout=new Promise(resolve=>{const timer=setTimeout(()=>resolve({incomplete:true}),45000);timer.unref();});
  const completion=await Promise.race([complete,timeout]);
  fs.writeSync(traceFile,']}');fs.closeSync(traceFile);traceFile=null;
  const bytes=fs.statSync(path.join(out,'trace.json')).size;
  fs.writeFileSync(path.join(out,'complete.json'),JSON.stringify({bytes,eventCount,...completion,inputEvents:input.events.length,imeEvents:input.events.filter(e=>e.type.startsWith('composition')).length}));
  console.log(JSON.stringify({complete:!completion.incomplete,out,bytes,eventCount,inputEvents:input.events.length}));
 }finally{
  if(tracing&&page)await page.call('Tracing.end').catch(()=>{});
  if(traceFile!==null){fs.writeSync(traceFile,']}');fs.closeSync(traceFile);}
  if(page){await page.call('Runtime.evaluate',{expression:'window.__lingerNativeTrace?.remove()'}).catch(()=>{});page.close();}browser.close();
 }
})().catch(error=>{console.error(error);process.exitCode=1;});
