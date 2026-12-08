// Native read-only protocol/asset verification; --sample captures real input
// and wire sizes for 45 seconds without typing, submitting or resizing.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto');
const {mainPage}=require('./desktop-cdp.cjs');
const root=path.resolve(__dirname,'..');
const digest=value=>crypto.createHash('sha256').update(value).digest('hex');
function install(maxAgeMs=90000) {
  window.__lingerCompactProbe?.remove();
  const frames=[],events=[],tasks=[],listeners=[];let observer,listenerId,callback,expiry;
  const internals=window.__TAURI_INTERNALS__,original=internals.invoke;
  const append=(rows,item)=>{rows.push(item);if(rows.length>4000)rows.shift();};
  const onInput=event=>{
    if(!event.target?.closest?.('.linger-ui-composer__editable'))return;
    const at=performance.now(),stamp=event.timeStamp>performance.timeOrigin?event.timeStamp-performance.timeOrigin:event.timeStamp;
    const row={type:event.type,at,queueMs:Math.max(0,at-stamp),composing:!!event.isComposing,trusted:event.isTrusted};
    append(events,row);requestAnimationFrame(()=>row.frameWaitMs=performance.now()-at);
  };
  for(const type of ['keydown','beforeinput','input','compositionstart','compositionupdate','compositionend']){
    document.addEventListener(type,onInput,true);listeners.push(type);
  }
  if(PerformanceObserver.supportedEntryTypes.includes('longtask')){
    observer=new PerformanceObserver(list=>{for(const task of list.getEntries())append(tasks,{at:task.startTime,ms:task.duration});});observer.observe({type:'longtask'});
  }
  const probe={frames,events,tasks,started:performance.now(),remove:async()=>{
    clearTimeout(expiry);for(const type of listeners)document.removeEventListener(type,onInput,true);observer?.disconnect();
    if(listenerId!=null){const id=listenerId;listenerId=null;await original.call(internals,'plugin:event|unlisten',{event:'linger:state',eventId:id}).catch(()=>{});}
    if(callback!=null)internals.unregisterCallback?.(callback);
  }};
  window.__lingerCompactProbe=probe;
  callback=internals.transformCallback(event=>{
    const frame=event.payload,text=JSON.stringify(frame);
    append(frames,{at:performance.now(),kind:frame.desktopSync?.kind||'legacy',utf8Bytes:new TextEncoder().encode(text).length,
      utf16Bytes:text.length*2,sessionUpserts:frame.sessionUpserts?.length||0,messageUpserts:(frame.messagePatches||[]).reduce((n,p)=>n+p.upserts.length,0)});
  });
  expiry=setTimeout(()=>probe.remove(),maxAgeMs);
  return original.call(internals,'plugin:event|listen',{event:'linger:state',target:{kind:'Any'},handler:callback})
    .then(id=>{listenerId=id;return {installed:true,deadlineSeconds:maxAgeMs/1000};});
}
(async()=>{
 const page=await mainPage();
 try{
  const metadata=JSON.parse(fs.readFileSync(path.join(root,'.linger-recon/desktop-state-build.json'),'utf8').replace(/^\uFEFF/,''));
  const assets=[];
  for(const relative of ['frontend/assets/desktop-state-sync.js','frontend/assets/tauriBridge-BTqWWwpF.js']){
    const url='/'+relative.slice('frontend/'.length);
    const source=await page.evaluate(`fetch(${JSON.stringify(url)}).then(r=>{if(!r.ok)throw Error('asset HTTP '+r.status);return r.text()})`);
    const sha256=digest(source),expected=metadata.assets.find(row=>row.path===relative).sha256;
    assert.equal(sha256,expected,'Installed asset matches the tested build: '+relative);assets.push({path:relative,sha256});
  }
  const protocol=await page.evaluate(`(async()=>{
    const internals=__TAURI_INTERNALS__,original=internals.invoke,calls=[];
      const url=performance.getEntriesByType('resource').find(row=>row.name.includes('/assets/tauriBridge-BTqWWwpF.js'))?.name||'/assets/tauriBridge-BTqWWwpF.js';
      const timed=async(task,name)=>{let timer;try{return await Promise.race([task,new Promise((_,reject)=>{timer=setTimeout(()=>reject(Error(name+' exceeded 5 seconds')),5000);})]);}finally{clearTimeout(timer);}};
      const module=await timed(import(url),'bridge module import');
      const timings={};let at=performance.now();
      await timed(module.nt(),'first compact state refresh');timings.firstUiRefreshMs=performance.now()-at;
      at=performance.now();
      const baseline=await timed(original.call(internals,'get_desktop_state',{}),'baseline protocol check');
      timings.baselineMs=performance.now()-at;
      calls.push({cmd:'get_desktop_state',known:false,kind:baseline.desktopSync?.kind});
      if(baseline.desktopSync?.kind!=='snapshot')throw Error('Missing desktop baseline');
      at=performance.now();
      const batch=await timed(original.call(internals,'get_desktop_state',{knownEpoch:baseline.desktopSync.epoch,knownSequence:baseline.desktopSync.sequence}),'replay protocol check');
      timings.replayMs=performance.now()-at;
      calls.push({cmd:'get_desktop_state',known:true,kind:batch.desktopSync?.kind,frames:batch.frames?.length});
      at=performance.now();
      const state=await timed(module.nt(),'second compact state refresh');timings.secondUiRefreshMs=performance.now()-at;
      const native=await original.call(internals,'plugin:window|inner_size',{label:'linger-authorized-main'});
      return {calls,timings,sessions:state.sessions.length,messages:state.sessions.reduce((n,s)=>n+s.messages.length,0),
        baselineSessions:baseline.state.sessions.length,baselineMessages:baseline.state.sessions.reduce((n,s)=>n+s.messages.length,0),
        ready:document.readyState,editor:!!document.querySelector('.linger-ui-composer__editable'),
        layout:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio,native,fits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3}};
  })()`);
  fs.writeFileSync(path.join(root,'.linger-recon/desktop-state-protocol-diagnostic.json'),JSON.stringify(protocol,null,2));
  assert.ok(protocol.calls.some(call=>call.cmd==='get_desktop_state'&&call.known&&call.kind==='batch'),'Existing UI refreshes through compact replay: '+JSON.stringify(protocol.calls));
  assert.equal(protocol.sessions,protocol.baselineSessions,'UI preserves every session');
  assert.equal(protocol.messages,protocol.baselineMessages,'UI preserves every message');
  assert.equal(protocol.ready,'complete');assert.equal(protocol.layout.fits,true,'Native DPI and viewport fit');
  const verification={ok:true,assets,...protocol};
  fs.writeFileSync(path.join(root,'.linger-recon/desktop-state-runtime.json'),JSON.stringify(verification,null,2));
  console.log(JSON.stringify(verification));
  if(process.argv.includes('--sample')||process.argv.includes('--sample-on-input')){
    const armed=process.argv.includes('--sample-on-input');
    console.log(JSON.stringify(await page.evaluate('('+install.toString()+')('+(armed?300000:90000)+')')));
    if(armed){
      const deadline=Date.now()+180000;
      while(Date.now()<deadline){
        await new Promise(resolve=>setTimeout(resolve,1000));
        if(await page.evaluate('window.__lingerCompactProbe.events.some(e=>e.trusted)')){
          await new Promise(resolve=>setTimeout(resolve,30000));break;
        }
      }
    }else await new Promise(resolve=>setTimeout(resolve,45000));
    const report=await page.evaluate(`(async()=>{const p=window.__lingerCompactProbe;const value={started:p.started,ended:performance.now(),frames:p.frames,events:p.events,tasks:p.tasks};await p.remove();delete window.__lingerCompactProbe;return value;})()`);
    fs.writeFileSync(path.join(root,'.linger-recon/'+(armed?'desktop-state-ime-sample.json':'desktop-state-runtime-sample.json')),JSON.stringify(report,null,2));
    console.log(JSON.stringify({sampleComplete:true,inputEvents:report.events.length,frames:report.frames.length,longTasks:report.tasks.length,maxWireBytes:Math.max(0,...report.frames.map(frame=>frame.utf16Bytes))}));
  }
 }finally{page.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
