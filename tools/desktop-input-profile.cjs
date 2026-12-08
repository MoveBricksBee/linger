// Passive, bounded native WebView CPU and input timing sample. Never types or sends.
'use strict';
const fs=require('node:fs'),path=require('node:path');
const out=process.env.LINGER_INPUT_PROFILE_DIR?path.resolve(process.env.LINGER_INPUT_PROFILE_DIR):path.resolve(__dirname,'../.linger-recon/input-profile');
fs.mkdirSync(out,{recursive:true});
const stop=path.join(out,'stop');
if(fs.existsSync(stop))fs.unlinkSync(stop);
function install(){
 window.__lingerTypingSample?.remove();
 const events=[],tasks=[],frames=[],timings=[],observers=[],listeners=[];
 const add=(list,row)=>{list.push(row);if(list.length>2000)list.shift();};
 const started=performance.now();
 const onEvent=e=>{
  const editor=e.target?.closest?.('textarea,input,[contenteditable="true"]');
  if(!editor||editor.type==='password')return;
  const now=performance.now(),stamp=e.timeStamp>performance.timeOrigin?e.timeStamp-performance.timeOrigin:e.timeStamp;
  const row={type:e.type,at:now,trusted:e.isTrusted,composing:!!e.isComposing,inputType:e.inputType,
   queueMs:Math.max(0,now-stamp),hidden:document.hidden,inComposer:!!editor.closest('.linger-ui-composer'),tag:editor.tagName};
  add(events,row);
  requestAnimationFrame(()=>{row.frameWaitMs=performance.now()-now;});
 };
 for(const type of ['keydown','beforeinput','input','compositionstart','compositionupdate','compositionend']){
  document.addEventListener(type,onEvent,true);listeners.push([type,onEvent]);
 }
 for(const type of ['longtask','long-animation-frame','event']){
  if(!PerformanceObserver.supportedEntryTypes.includes(type))continue;
  const observer=new PerformanceObserver(list=>{
   for(const e of list.getEntries()){
    if(type==='longtask')add(tasks,{at:e.startTime,ms:e.duration});
    if(type==='event'&&e.startTime>=started)add(timings,{type:e.name,at:e.startTime,queueMs:e.processingStart-e.startTime,
      handlerMs:e.processingEnd-e.processingStart,totalMs:e.duration,interactionId:e.interactionId});
    if(type==='long-animation-frame')add(frames,{at:e.startTime,ms:e.duration,blockingMs:e.blockingDuration,
      styleLayoutAt:e.styleAndLayoutStart,renderAt:e.renderStart,scripts:Array.from(e.scripts||[],s=>({
       ms:s.duration,forcedLayoutMs:s.forcedStyleAndLayoutDuration,invoker:s.invoker,
       functionName:s.sourceFunctionName,url:s.sourceURL,position:s.sourceCharPosition}))});
   }
  });
  observer.observe(type==='event'?{type,durationThreshold:16}:{type});observers.push(observer);
 }
 const original=window.__TAURI_INTERNALS__?.invoke;
 const wrapper=original&&function(cmd,args,options){
  const at=performance.now();
  return original.call(this,cmd,args,options).finally(()=>add(ipc,{cmd,at,ms:performance.now()-at}));
 };
 const ipc=[];
 if(wrapper)window.__TAURI_INTERNALS__.invoke=wrapper;
 window.__lingerTypingSample={events,tasks,frames,timings,ipc,started,
  report:()=>({started,ended:performance.now(),events,tasks,frames,timings,ipc,hidden:document.hidden,
   domNodes:document.getElementsByTagName('*').length,messages:document.querySelectorAll('[data-linger-message-id]').length,
   animations:document.getAnimations().length}),
  remove(){for(const [type,fn]of listeners)document.removeEventListener(type,fn,true);
   for(const observer of observers)observer.disconnect();
   if(window.__TAURI_INTERNALS__?.invoke===wrapper)window.__TAURI_INTERNALS__.invoke=original;
   delete window.__lingerTypingSample;}
 };
 return {installed:true,started,capturesText:false};
}
(async()=>{
 const port=process.env.LINGER_CDP_PORT||'9336';
 const version=await(await fetch('http://127.0.0.1:'+port+'/json/version',{signal:AbortSignal.timeout(5000)})).json();
 async function connect(url){
  const ws=new WebSocket(url),pending=new Map();let seq=0;
  await new Promise((resolve,reject)=>{const timer=setTimeout(()=>{ws.close();reject(Error('CDP open timeout'));},5000);
   ws.onopen=()=>{clearTimeout(timer);resolve();};ws.onerror=()=>{clearTimeout(timer);reject(Error('CDP socket error'));};});
  ws.onmessage=event=>{const m=JSON.parse(event.data),p=pending.get(m.id);if(!p)return;clearTimeout(p.timer);pending.delete(m.id);m.error?p.reject(Error(m.error.message)):p.resolve(m.result);};
  ws.onclose=()=>{for(const p of pending.values()){clearTimeout(p.timer);p.reject(Error('CDP disconnected'));}pending.clear();};
  return {close:()=>ws.close(),call:(method,params={})=>new Promise((resolve,reject)=>{
   const id=++seq,timer=setTimeout(()=>{pending.delete(id);reject(Error(method+' timeout'));},20000);
   pending.set(id,{resolve,reject,timer});ws.send(JSON.stringify({id,method,params}));})};
 }
 const browser=await connect(version.webSocketDebuggerUrl);
 let target;
 try{target=(await browser.call('Target.getTargets')).targetInfos.find(t=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(t.url));}
 finally{browser.close();}
 if(!target)throw Error('Linger main WebView missing');
 const cdp=await connect('ws://127.0.0.1:'+port+'/devtools/page/'+target.targetId);
 const evaluate=async expression=>{const r=await cdp.call('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});if(r.exceptionDetails)throw Error(r.exceptionDetails.text);return r.result.value;};
 let recording=false;
 try{
  console.log(JSON.stringify(await evaluate('('+install.toString()+')()')));
  await cdp.call('Profiler.enable');await cdp.call('Profiler.setSamplingInterval',{interval:5000});
  await cdp.call('Profiler.start');recording=true;
  fs.writeFileSync(path.join(out,'started.json'),JSON.stringify({at:new Date().toISOString(),limitSeconds:240}));
  const deadline=Date.now()+240000;
  while(!fs.existsSync(stop)&&Date.now()<deadline)await new Promise(r=>setTimeout(r,500));
  const {profile}=await cdp.call('Profiler.stop');recording=false;
  fs.writeFileSync(path.join(out,'main.cpuprofile'),JSON.stringify(profile));
  const report=await evaluate('window.__lingerTypingSample.report()');
  const nodes=new Map(profile.nodes.map(n=>[n.id,n]));
  const costs=new Map();
  for(let i=0;i<(profile.samples||[]).length;i++){
   const n=nodes.get(profile.samples[i]);if(!n)continue;
   const f=n.callFrame,key=[f.functionName,f.url,f.lineNumber].join('|');
   const row=costs.get(key)||{name:f.functionName,url:f.url,line:f.lineNumber+1,selfMs:0};
   row.selfMs+=(profile.timeDeltas?.[i]||5000)/1000;costs.set(key,row);
  }
  report.cpuTop=Array.from(costs.values()).sort((a,b)=>b.selfMs-a.selfMs).slice(0,35);
  const summary=list=>{const sorted=list.filter(Number.isFinite).sort((a,b)=>a-b);return {count:sorted.length,p50:sorted[Math.floor(sorted.length*.5)]||0,p95:sorted[Math.floor(sorted.length*.95)]||0,max:sorted.at(-1)||0};};
  report.summary={inputEvents:report.events.length,imeEvents:report.events.filter(e=>e.type.startsWith('composition')).length,
   composerEvents:report.events.filter(e=>e.inComposer).length,queueMs:summary(report.events.map(e=>e.queueMs)),
   frameWaitMs:summary(report.events.map(e=>e.frameWaitMs)),longTasks:summary(report.tasks.map(t=>t.ms)),
   eventTotalMs:summary(report.timings.map(e=>e.totalMs)),longFrames:summary(report.frames.map(f=>f.ms))};
  fs.writeFileSync(path.join(out,'report.json'),JSON.stringify(report,null,2));
  console.log(JSON.stringify({summary:report.summary,cpuTop:report.cpuTop.slice(0,12)},null,2));
 }finally{
  if(recording)await cdp.call('Profiler.stop').catch(()=>{});
  await evaluate('window.__lingerTypingSample?.remove()').catch(()=>{});cdp.close();
 }
})().catch(error=>{console.error(error);process.exitCode=1;});
