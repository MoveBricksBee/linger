// Past-turn disclosure continuity and delayed body hydration in real phone UI.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {pathToFileURL}=require('node:url');
const fixture=fs.readFileSync(path.join(__dirname,'mobile-chat-scroll-smoke.cjs'),'utf8');
const controls={hold:false,fail:false,pending:[],body:null,latestBody:null};
const setup=fixture.slice(0,fixture.indexOf('(async()=>')).replace("if(route==='/api/mirror/archive')return json",`
 if(route==='/api/mirror/archive'&&q.kind==='step'&&['history-0','latest'].includes(q.bubbleId)){
  if(controls.hold&&q.bubbleId==='history-0')await new Promise(resolve=>controls.pending.push(resolve));
  if(controls.fail&&q.bubbleId==='history-0'){res.statusCode=503;return json({error:'fixture body failure'});}
  return json({body:q.bubbleId==='latest'?controls.latestBody:controls.body});
 }
 if(route==='/api/mirror/archive')return json`);
const host=new Function('require','__dirname','controls',setup+`
 return {server,streams,errors,sid,emitMirror,emitState,
 configure(map){files=map;runtime='waitingUser';messages=[
 {id:'old-question',role:'user',body:'检查上一轮执行过程',ts:1000},
 {id:'old-answer',role:'assistant',body:'上一轮完成。',ts:2000},
 {id:'new-question',role:'user',body:'开始下一轮',ts:3000},
 {id:'new-answer',role:'assistant',body:'当前轮完成。',ts:4000}];}};
`)(require,__dirname,controls);
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const baseline=process.argv.includes('--baseline');
const revisionBaseline=process.argv.includes('--revision-baseline');
const errorBaseline=process.argv.includes('--error-baseline');
const engine=process.argv.includes('--engine=webkit')?'webkit':'chromium';
const out=path.resolve(process.env.LINGER_MOBILE_MIRROR_HISTORY_OUT||path.resolve(__dirname,'../output/mirror-stability-20261117'),(engine==='webkit'?'webkit-':'')+(errorBaseline?'error-before':revisionBaseline?'revision-before':baseline?'history-before':'history-after'));
const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
let browser;const results=[];
const tool=(id,owner,output='READING_ANCHOR\n已完成检查')=>({bubbleId:id,kind:'tool',label:'shell',status:'completed',detail:'echo '+id,
 facet:{type:'term',command:'echo '+id,output,exitCode:0,sourceUserId:owner}});
const release=()=>{controls.hold=false;for(const resolve of controls.pending)resolve();controls.pending=[];};
(async()=>{
 fs.mkdirSync(out,{recursive:true});host.configure((await import(pathToFileURL(path.resolve(__dirname,'../relay/phone-shell.mjs')).href)).phoneSourceFiles());
 await new Promise(resolve=>host.server.listen(0,'127.0.0.1',resolve));
 browser=engine==='webkit'?await require(process.env.LINGER_PLAYWRIGHT_MODULE||'D:/Python/Lib/site-packages/playwright/driver/package').webkit.launch({headless:true})
  :await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 for(const width of [320,390,430]){
  controls.body=null;controls.fail=false;controls.latestBody={kind:'term',command:'echo latest',output:'LATEST_BODY_V1',exitCode:0};release();
  const rows=[...Array.from({length:12},(_,i)=>tool('history-'+i,'old-question')),tool('latest','new-question')];host.emitMirror(rows);
  const page=await browser.newPage();page.setDefaultTimeout(12000);page.on('pageerror',error=>host.errors.push(error.message));
  if(engine==='webkit'){
   page.setViewport=({width,height})=>page.setViewportSize({width,height});page.evaluateOnNewDocument=(fn,arg)=>page.addInitScript(fn,arg);
   const waitForFunction=page.waitForFunction.bind(page);page.waitForFunction=(fn,options,arg)=>waitForFunction(fn,arg,options);
  }
  await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(()=>localStorage.setItem('linger.partition.'+JSON.stringify([location.origin,'fixture-user','chat-scroll-fixture'])+'.linger.mobile.clientEngine.v1','chatgpt'));
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  const tap=selector=>page.$eval(selector,node=>node.click());
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');await tap('.session-item[data-session-id="'+host.sid+'"]');
  await page.waitForSelector('.turn-history .turn-live-head');await tap('.turn-history .turn-live-head');
  const target='.turn-history [data-step-id="history-2"]';await page.waitForSelector(target+' details');
  await page.$eval(target,node=>node.querySelector('details').open=true);
  await page.waitForSelector(target+' .linger-format-output');
  await page.$eval(target,node=>{const details=node.querySelector('details');details.open=true;details.querySelector('summary').focus({preventScroll:true});
   const text=node.querySelector('.linger-format-output').firstChild;document.getSelection().setBaseAndExtent(text,0,text,14);
   window.__historyStable={row:node,details,summary:details.querySelector('summary')};});await wait(80);
  rows[2]=tool('history-2','old-question','READING_ANCHOR\n追加的历史日志');host.emitMirror(rows);await wait(150);
  const continuity=await page.$eval(target,node=>({rowRetained:node===window.__historyStable.row,detailsRetained:node.querySelector('details')===window.__historyStable.details,
   focusRetained:document.activeElement===window.__historyStable.summary,selection:document.getSelection().toString()}));
  await page.evaluate(()=>document.getSelection().removeAllRanges());
  controls.hold=true;controls.body={kind:'term',command:'echo history-0',output:Array.from({length:100},(_,i)=>'延迟补齐 '+i).join('\n'),exitCode:0};
  await page.$eval('.turn-history [data-step-id="history-0"] details',node=>node.open=true);
  await page.waitForFunction(()=>document.querySelector('.turn-history [data-step-id="history-0"] details').open);await wait(80);
  assert.equal(controls.pending.length,1,'A real body request is held');
  const before=await page.$eval('.turn-history [data-step-id="history-1"]',node=>{
   const body=node.closest('.turn-live-steps');body.scrollTop+=node.getBoundingClientRect().top-body.getBoundingClientRect().top-5;
   return {offset:node.getBoundingClientRect().top-body.getBoundingClientRect().top,top:body.scrollTop};
  });
  release();await page.waitForFunction(()=>document.querySelector('.turn-history [data-step-id="history-0"] .linger-format-output')?.textContent.includes('延迟补齐 99'));await wait(100);
  const after=await page.$eval('.turn-history [data-step-id="history-1"]',node=>({offset:node.getBoundingClientRect().top-node.closest('.turn-live-steps').getBoundingClientRect().top}));
  await page.focus(target+' summary');await page.keyboard.press('Space');
  await page.waitForFunction(()=>!document.querySelector('.turn-history [data-step-id="history-2"] details').open,{timeout:2000});
  await page.keyboard.press('Enter');await page.waitForFunction(()=>document.querySelector('.turn-history [data-step-id="history-2"] details').open);
  const keyboard=await page.$eval(target+' summary',node=>document.activeElement===node);
  const retry=await page.evaluate(async()=>{
   const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));let calls=0;
   const until=async check=>{for(let i=0;i<150;i++){if(check())return true;await pause(20);}return false;};
   const options={composerId:'history-retry-fixture',request:async()=>{calls++;await pause(20);if(calls===1)throw Error('fixture network failure');return {body:{kind:'term',command:'echo retry',output:'RECOVERED_OUTPUT',exitCode:0}};}};
   const details=window.lingerFormat.renderStep({bubbleId:'retry',kind:'tool',status:'completed',revision:'1',facet:{type:'term',command:'echo retry',exitCode:0}},options);
   details.style.cssText='position:fixed;left:-10000px';document.body.append(details);const summary=details.querySelector('summary');summary.focus({preventScroll:true});
   details.open=true;const errorVisible=await until(()=>Array.from(details.children).some(node=>!node.hidden&&node.textContent.includes('fixture network failure')));
   details.open=false;await pause(10);details.open=true;
   const recovered=await until(()=>details.textContent.includes('RECOVERED_OUTPUT'));details.open=false;await pause(10);details.open=true;await pause(20);
   const result={errorVisible,recovered,calls,focusRetained:document.activeElement===summary};details.remove();return result;
  });
  await tap('#turn-live .turn-live-head');await page.waitForSelector('#turn-live [data-step-id="latest"] details');
  await tap('#turn-live [data-step-id="latest"] summary');await page.waitForFunction(()=>document.querySelector('#turn-live [data-step-id="latest"] .linger-format-output')?.textContent==='LATEST_BODY_V1');
  await page.$eval('#turn-live [data-step-id="latest"]',node=>window.__revisionLatest=node);
  controls.body={kind:'term',command:'echo history-0',output:'HISTORY_BODY_V2',exitCode:0};
  controls.latestBody={kind:'term',command:'echo latest',output:'LATEST_BODY_V2',exitCode:0};
  // The source preview and status are unchanged; only the body revision moves.
  host.emitMirror(rows);await wait(180);
  if(!revisionBaseline)await page.waitForFunction(()=>document.querySelector('#turn-live [data-step-id="latest"] .linger-format-output')?.textContent==='LATEST_BODY_V2'
   &&document.querySelector('.turn-history [data-step-id="history-0"] .linger-format-output')?.textContent==='HISTORY_BODY_V2');
  const revisionRefresh=await page.evaluate(()=>({
   current:document.querySelector('#turn-live [data-step-id="latest"] .linger-format-output')?.textContent==='LATEST_BODY_V2',
   history:document.querySelector('.turn-history [data-step-id="history-0"] .linger-format-output')?.textContent==='HISTORY_BODY_V2',
   rowRetained:document.querySelector('#turn-live [data-step-id="latest"]')===window.__revisionLatest}));
  controls.hold=true;controls.fail=true;host.emitMirror(rows);
  const requestDeadline=Date.now()+5000;while(!controls.pending.length&&Date.now()<requestDeadline)await wait(20);
  assert.equal(controls.pending.length,1);
  const errorBefore=await page.$eval('.turn-history [data-step-id="history-1"]',node=>{
   const body=node.closest('.turn-live-steps');body.scrollTop+=node.getBoundingClientRect().top-body.getBoundingClientRect().top-5;
   return node.getBoundingClientRect().top-body.getBoundingClientRect().top;
  });release();
  await page.waitForFunction(()=>document.querySelector('.turn-history [data-step-id="history-0"] details > p')?.textContent.includes('重新展开可重试'));await wait(80);
  const errorDrift=await page.$eval('.turn-history [data-step-id="history-1"]',(node,before)=>Math.abs(node.getBoundingClientRect().top-node.closest('.turn-live-steps').getBoundingClientRect().top-before),errorBefore);
  const result={width,continuity,anchorDrift:Math.abs(after.offset-before.offset),keyboard,retry,revisionRefresh,errorDrift,overflow:await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth+1)};results.push(result);
  await page.screenshot({path:path.join(out,width+'-history.png')});
  if(!baseline){assert.deepEqual(continuity,{rowRetained:true,detailsRetained:true,focusRetained:true,selection:'READING_ANCHOR'});assert.ok(result.anchorDrift<2,JSON.stringify(result));assert.equal(keyboard,true);assert.deepEqual(retry,{errorVisible:true,recovered:true,calls:2,focusRetained:true});if(!revisionBaseline)assert.deepEqual(revisionRefresh,{current:true,history:true,rowRetained:true});if(!errorBaseline)assert.ok(errorDrift<2,JSON.stringify(result));assert.equal(result.overflow,false);}
  await page.close();
 }
 assert.deepEqual(host.errors,[]);console.log(JSON.stringify({ok:true,engine,baseline,results}));
})().catch(error=>{console.error(error);process.exitCode=1;}).finally(async()=>{
 release();await browser?.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();await new Promise(resolve=>host.server.close(resolve));
 fs.writeFileSync(path.join(out,'result.json'),JSON.stringify({ok:!process.exitCode,engine,baseline,results,errors:host.errors},null,2));
});
