// Real phone UI, isolated SSE. Measures node continuity and reading stability.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const host=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>')).replaceAll('since:1','since:Date.now()')+`
 return {server,streams,errors,sid,message,emitState,emitMirror,
 configure(map){files=map;},messages(value){messages=value;},runtime(value){runtime=value;}};
`)(require,__dirname);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const baseline=process.argv.includes('--baseline');
const reviewBaseline=process.argv.includes('--review-baseline');
const engine=process.argv.includes('--engine=webkit')?'webkit':'chromium';
const out=path.resolve(process.env.LINGER_MOBILE_MIRROR_STABILITY_OUT||path.resolve(__dirname,'../output/mirror-stability-20261117'),(engine==='webkit'?'webkit-':'')+(reviewBaseline?'review-before':baseline?'before':'after'));
const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let browser;
const results=[];
const command=(output,status='loading')=>({bubbleId:'stability-command',kind:'tool',label:'run_terminal_command_v2',
 status,expandable:true,detail:'node tools/check.cjs',facet:{type:'term',command:'node tools/check.cjs',shell:'powershell',output,...(status==='completed'?{exitCode:0}:{})}});
(async()=>{
 fs.mkdirSync(out,{recursive:true});
 host.configure((await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles());
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=engine==='webkit'?await require(process.env.LINGER_PLAYWRIGHT_MODULE||'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({headless:true})
  :await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 for(const width of [320,390,430]){
  host.runtime('waitingUser');host.messages([host.message('question','user','检查镜像更新，保留当前阅读位置。')]);host.emitMirror([]);
  const page=await browser.newPage();page.setDefaultTimeout(12000);page.on('pageerror',error=>host.errors.push(error.message));
  if(engine==='webkit'){
   page.setViewport=({width,height})=>page.setViewportSize({width,height});page.evaluateOnNewDocument=(fn,arg)=>page.addInitScript(fn,arg);
   const waitForFunction=page.waitForFunction.bind(page);page.waitForFunction=(fn,options,arg)=>waitForFunction(fn,arg,options);
   page.emulateMediaFeatures=features=>page.emulateMedia({reducedMotion:features.find(feature=>feature.name==='prefers-reduced-motion')?.value||'no-preference'});
  }
  await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(width=>{
   localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt');
   localStorage.setItem('linger.mobile.theme.v1',width===390?'light':'dark');
  },width);
  if(width===430)await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  const tap=selector=>page.$eval(selector,node=>node.click());
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('#messages [data-msg-id="question"]');host.runtime('replying');host.emitState();
  const thought={bubbleId:'stability-thought',kind:'think',status:'completed',detail:'已定位刷新链路。接下来检查命令输出与滚动跟随。'};
  let output='READING_ANCHOR\n检查资源版本…';
  host.emitMirror([thought,command(output)]);
  const row='#turn-live [data-step-id="stability-command"]';
  await page.waitForSelector(row+' .linger-format-output');await wait(1000);
  await page.screenshot({path:path.join(out,width+'-running.png')});
  await page.$eval(row,node=>{
   const details=node.querySelector('details'),code=node.querySelector('code'),text=node.querySelector('.linger-format-output').firstChild;
   details.open=true;details.querySelector('summary').focus({preventScroll:true});
   document.getSelection().setBaseAndExtent(text,0,text,14);
   window.__stable={row:node,details,code,summary:details.querySelector('summary'),removed:0};
   window.__stable.observer=new MutationObserver(records=>{for(const record of records)window.__stable.removed+=Array.from(record.removedNodes).filter(n=>n===window.__stable.row).length;});
   window.__stable.observer.observe(node.parentNode,{childList:true});
  });
  for(let i=0;i<16;i++){output+='\n检查 '+i+'：通过';host.emitMirror([thought,command(output)]);await wait(25);}
  host.emitMirror([thought,command(output,'completed')]);await wait(1000);
  const continuity=await page.$eval(row,node=>{
   const saved=window.__stable;saved.observer.disconnect();
   return {rowRetained:node===saved.row,detailsRetained:node.querySelector('details')===saved.details,codeRetained:node.querySelector('code')===saved.code,
    focusRetained:document.activeElement===saved.summary,selection:document.getSelection().toString(),removed:saved.removed,
    commandCopies:Array.from(node.querySelectorAll('code')).filter(code=>code.textContent==='node tools/check.cjs').length,
    richTyping:!!node.querySelector('.turn-step-stream'),output:node.querySelector('.linger-format-output')?.textContent};
  });
  const sheetRow='#turn-live [data-step-id="stability-command"]';await page.waitForSelector(sheetRow+' details');
  await page.$eval(sheetRow,node=>{const details=node.querySelector('details');details.open=true;details.querySelector('summary').focus({preventScroll:true});window.__sheetStable={node,details,summary:details.querySelector('summary')};});
  await wait(100);
  host.emitMirror([thought,command(output+'\n补齐结果','completed')]);await wait(150);
  const sheet=await page.$eval(sheetRow,node=>({rowRetained:node===window.__sheetStable.node,detailsRetained:node.querySelector('details')===window.__sheetStable.details,focusRetained:document.activeElement===window.__sheetStable.summary,open:node.querySelector('details').open}));
  await page.screenshot({path:path.join(out,width+'-chat.png')});
  let longOutput='READING_ANCHOR\n'+Array.from({length:100},(_,i)=>'阅读位置检查 '+i).join('\n');
  host.emitMirror([thought,command(longOutput)]);await wait(150);
  const readingTop=await page.$eval('#turn-live .turn-live-steps',node=>{
   const text=node.querySelector('[data-step-id="stability-command"] .linger-format-output').firstChild;
   node.scrollTop=node.scrollHeight-node.clientHeight-160;
   document.getSelection().setBaseAndExtent(text,0,text,14);return node.scrollTop;
  });await wait(30);
  longOutput+='\n'+Array.from({length:20},(_,i)=>'迟到输出 '+i).join('\n');
  host.emitMirror([thought,command(longOutput)]);await wait(150);
  const selectionReading=await page.$eval('#turn-live .turn-live-steps',(node,before)=>({drift:Math.abs(node.scrollTop-before),selection:document.getSelection().toString()}),readingTop);
  await page.evaluate(()=>document.getSelection().removeAllRanges());
  const overflow=await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1);
  const transitions=baseline?null:await page.evaluate(async()=>{
   const api=window.lingerFormat,mount=document.createElement('div');mount.style.cssText='position:fixed;left:-10000px';document.body.append(mount);
   let body={kind:'tool',input:'{"query":"old"}',output:'OLD_GENERIC_BODY'};
   const options={composerId:'transition-fixture',request:async()=>({body})};
   const step={bubbleId:'transition-tool',kind:'tool',status:'loading',revision:'1',detail:'旧任务'};
   const details=api.renderStep(step,options);mount.append(details);await new Promise(resolve=>setTimeout(resolve,20));
   details.open=false;
   api.updateStep(details,{...step,revision:'2',detail:'新任务'},options);
   const staleBody=details.textContent.includes('OLD_GENERIC_BODY');
   body={kind:'none'};
   api.updateStep(details,{...step,revision:'3',status:'completed',facet:{type:'term',command:'echo new',output:'NEW_COMMAND_OUTPUT',exitCode:0}},options);
   const commandTransition=details.dataset.command==='true'&&details.querySelector('summary').textContent.includes('命令成功')&&!details.textContent.includes('OLD_GENERIC_BODY');
   const textAccepted=api.updateStep(details,{...step,kind:'text',revision:'4',detail:'应使用普通回复展示'},options);
   const mirrorApi=window.lingerChatgptMirror;delete window.lingerChatgptMirror;
   let fallbackErrorVisible;
   try{
    const fallback=api.renderStep({...step,bubbleId:'fallback-error',status:'error',facet:{type:'term',command:'false',exitCode:7}});
    fallback.open=true;mount.append(fallback);fallbackErrorVisible=getComputedStyle(fallback.querySelector('.linger-format-error')).display!=='none';
   }finally{window.lingerChatgptMirror=mirrorApi;}
   mount.remove();return {staleBody,commandTransition,textAccepted,fallbackErrorVisible};
  });
  const race=baseline?null:await page.evaluate(async()=>{
   const pending=[],api=window.lingerFormat;
   const next=(revision,exitCode)=>({bubbleId:'race-command',kind:'tool',label:'shell',status:exitCode===7?'error':'loading',revision,
    facet:{type:'term',command:'node race.cjs',exitCode}});
   const options={composerId:'race-fixture',request:()=>new Promise(resolve=>pending.push(resolve))};
   const details=api.renderStep(next('1'),options);details.style.cssText='position:fixed;left:-10000px';document.body.append(details);
   await new Promise(resolve=>setTimeout(resolve,0));
   api.updateStep(details,next('2'),options);api.updateStep(details,next('3'),options);
   await new Promise(resolve=>setTimeout(resolve,0));const concurrent=pending.length;
   pending[0]({body:{kind:'term',command:'node race.cjs',output:'STALE_OUTPUT',exitCode:0}});
   await new Promise(resolve=>setTimeout(resolve,0));const stalePainted=details.textContent.includes('STALE_OUTPUT');
   const requests=pending.length;
   pending[1]({body:{kind:'term',command:'node race.cjs',output:'LATEST_OUTPUT',exitCode:0}});
   await new Promise(resolve=>setTimeout(resolve,0));const latestPainted=details.textContent.includes('LATEST_OUTPUT');
   api.updateStep(details,next('4',7),options);await new Promise(resolve=>setTimeout(resolve,0));
   const failureLabel=details.querySelector('summary').textContent;
   pending[2]({body:{kind:'term',command:'node race.cjs',output:'LATEST_OUTPUT',exitCode:7}});
   await new Promise(resolve=>setTimeout(resolve,0));
   const empty=next('5',0);empty.facet.output='';api.updateStep(details,empty,{...options,request:async()=>({body:{kind:'none'}})});
   await new Promise(resolve=>setTimeout(resolve,0));const emptyOutputCleared=!details.querySelector('.linger-format-output');details.remove();
   const scopeRequests=[],scopeStep={...next('same-revision'),bubbleId:'scope-rebind'};
   const scopeOptions={composerId:'scope-fixture',cacheScope:'provisional',request:()=>new Promise(resolve=>scopeRequests.push(resolve))};
   const scoped=api.renderStep(scopeStep,scopeOptions);scoped.style.cssText='position:fixed;left:-10000px';document.body.append(scoped);
   await new Promise(resolve=>setTimeout(resolve,0));
   const scopeRebound=api.updateStep(scoped,scopeStep,{...scopeOptions,cacheScope:'canonical'});
   scopeRequests[0]({body:{kind:'term',command:'node race.cjs',output:'OLD_SCOPE_BODY',exitCode:0}});
   await new Promise(resolve=>setTimeout(resolve,0));const scopeOldPainted=scoped.textContent.includes('OLD_SCOPE_BODY');
   const scopeRequestCount=scopeRequests.length;
   if(scopeRequests[1])scopeRequests[1]({body:{kind:'term',command:'node race.cjs',output:'CANONICAL_BODY',exitCode:0}});
   await new Promise(resolve=>setTimeout(resolve,0));const scopeLatestPainted=scoped.textContent.includes('CANONICAL_BODY');
   const otherComposerAccepted=api.updateStep(scoped,scopeStep,{...scopeOptions,composerId:'another-session'});
   scoped.open=false;await new Promise(resolve=>setTimeout(resolve,0));
   const closedOptions={...scopeOptions,cacheScope:'canonical-closed',request:async()=>({body:{kind:'none'}})};
   api.updateStep(scoped,scopeStep,closedOptions);const scopeClosedPreserved=!api.renderStep(scopeStep,closedOptions).open;scoped.remove();
   return {concurrent,requests,stalePainted,latestPainted,failureLabel,emptyOutputCleared,scopeRebound,scopeOldPainted,scopeRequestCount,scopeLatestPainted,otherComposerAccepted,scopeClosedPreserved};
  });
  const result={width,theme:width===390?'light':'dark',reducedMotion:width===430,continuity,sheet,overflow,race,transitions,selectionReading};results.push(result);
  if(!baseline){
   for(const key of ['rowRetained','detailsRetained','codeRetained','focusRetained'])assert.equal(continuity[key],true,key+' at '+width);
   assert.equal(continuity.selection,'READING_ANCHOR');assert.equal(continuity.removed,0);
   assert.equal(continuity.commandCopies,1,'One command presentation');assert.equal(continuity.richTyping,false,'Code and metadata must never be typewritten');
   assert.equal(continuity.output,output);assert.deepEqual(sheet,{rowRetained:true,detailsRetained:true,focusRetained:true,open:true});assert.equal(overflow,false);
   assert.equal(race.concurrent,1,'Serialize body requests during burst revisions');assert.equal(race.requests,2,'Coalesce to the latest revision');
   assert.equal(race.stalePainted,false);assert.equal(race.latestPainted,true);assert.ok(race.failureLabel.includes('退出码 7'));
   assert.equal(race.emptyOutputCleared,true,'An authoritative empty preview clears the previous output');
   assert.equal(race.scopeRebound,true);assert.equal(race.scopeOldPainted,false);assert.equal(race.scopeRequestCount,2);assert.equal(race.scopeLatestPainted,true);assert.equal(race.otherComposerAccepted,false);
   assert.equal(race.scopeClosedPreserved,true);
   if(!reviewBaseline){assert.deepEqual(transitions,{staleBody:false,commandTransition:true,textAccepted:false,fallbackErrorVisible:true});assert.ok(selectionReading.drift<2,'Selecting output pauses drawer following');assert.equal(selectionReading.selection,'READING_ANCHOR');}
  }
  await page.close();
 }
 assert.deepEqual(host.errors,[]);fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({engine,baseline,results,pageErrors:host.errors},null,2));
 console.log(JSON.stringify({ok:true,engine,baseline,results}));
})().catch(error=>{fs.writeFileSync(path.join(out,'failure.json'),JSON.stringify({error:error.stack,results,pageErrors:host.errors},null,2));console.error(error);if(host.errors.length)console.error(host.errors);process.exitCode=1;}).finally(async()=>{
 await browser?.close();for(const stream of host.streams)stream.end();await new Promise(resolve=>host.server.close(resolve));
});
