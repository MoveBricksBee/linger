// Actual phone shell and mirror, in an isolated Edge process. No desktop mutations.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const {pathToFileURL} = require('node:url'), cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture = fs.readFileSync(path.join(__dirname, 'mobile-turn-state-smoke.cjs'), 'utf8');
const host = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async()=>')) + `
  return {server,streams,emit,errors,failedAssets,sid,configure(map){files=map;engine='chatgpt';}};`)(require, __dirname);
let browser;
const png = fs.readFileSync(path.resolve(__dirname, '../frontend/assets/linger-icon.png'));
const images = new Map();
for (const key of ['a','b','c','d','e','f']) images.set(key.repeat(64), {name:'output-'+key+'.png',mode:'hold',reads:0,pending:new Set()});
const respond = (res, item, mode = item.mode) => {
  if (res.destroyed) return;
  if(!res.headersSent)res.setHeader('content-type','application/json');
  if (mode === 'error') { res.statusCode=502; res.end(JSON.stringify({error:'fixture image unavailable'})); }
  else res.end(JSON.stringify({name:item.name,mime:'image/png',size:png.length,data:(mode==='corrupt'?Buffer.from('not an image'):png).toString('base64')}));
};
const release = (key, mode='ok') => {
  const item=images.get(key.repeat(64));item.mode=mode;
  for (const res of item.pending) respond(res,item);item.pending.clear();
};
const original = host.server.listeners('request')[0]; host.server.removeAllListeners('request');
host.server.on('request',(req,res)=>{
  const url=new URL(req.url,'http://fixture');
  if (!url.pathname.startsWith('/api/artifacts/')) return original(req,res);
  const item=images.get(url.pathname.split('/').pop());
  assert.equal(url.searchParams.get('k'),'fixture','Image requests retain the phone authentication');
  assert.ok(item,'Only fixture-owned images are requested');item.reads++;
  res.setHeader('cache-control','no-store');res.setHeader('content-type','application/json');
  if(item.mode==='hold')res.flushHeaders();
  if (item.mode==='hold') {item.pending.add(res);res.on('close',()=>item.pending.delete(res));}
  else respond(res,item);
});
const link=key=>'[output-'+key+'.png](/__linger_artifacts/'+key.repeat(64)+'/output-'+key+'.png)';
const row=(id,detail)=>({bubbleId:id,kind:'text',label:'回复',status:'loading',live:true,detail});
const tick=()=>new Promise(resolve=>setImmediate(resolve));
const until=async(predicate,label)=>{
  const deadline=Date.now()+10000;
  while(!predicate()){
    assert.ok(Date.now()<deadline,label);
    await new Promise(resolve=>setTimeout(resolve,10));
  }
};
(async()=>{
  const {phoneSourceFiles} = await import(pathToFileURL(path.resolve(__dirname, '../relay/phone-shell.mjs')).href);
  host.configure(phoneSourceFiles());
  await new Promise(resolve=>host.server.listen(0, '127.0.0.1', resolve));
  browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const page = await browser.newPage(); page.setDefaultTimeout(15000);
  page.on('pageerror', error=>host.errors.push(error.message));
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.evaluateOnNewDocument(()=>{
    const scope=JSON.stringify([location.origin,'fixture-user','turn-fixture']);
    localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1','chatgpt');
    const nativeTimeout=window.setTimeout;
    window.setTimeout=(fn,ms,...args)=>nativeTimeout(fn,window.fastImageTimeout&&ms===30000?180:ms,...args);
  });
  await page.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  await page.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');
  await page.$eval('.session-item[data-session-id="'+host.sid+'"]', node=>node.click());
  await page.waitForSelector('#chat-screen:not([hidden])');
  const out=path.resolve(__dirname,'../.linger-recon/mobile-artifact-images-20261105');fs.mkdirSync(out,{recursive:true});
  const selector='#turn-live .linger-artifact-image';
  const emit=detail=>host.emit([row('image-reply',detail)]);
  const state=value=>page.waitForFunction((selector,value)=>[...document.querySelectorAll(selector)].length>0&&
    [...document.querySelectorAll(selector)].every(card=>card.dataset.state===value),{},selector,value);
  emit(link('a')+'\n\n'+link('a'));
  await page.waitForFunction(()=>document.querySelectorAll('#turn-live .linger-artifact-image').length===2);
  const pending=await page.$eval(selector,card=>({state:card.dataset.state,busy:card.getAttribute('aria-busy'),
    hidden:getComputedStyle(card.querySelector('img')).visibility,height:card.getBoundingClientRect().height,
    sweep:getComputedStyle(card.querySelector('.linger-artifact-image-placeholder'),'::before').animationName,
    gradient:getComputedStyle(card.querySelector('.linger-artifact-image-placeholder'),'::before').backgroundImage}));
  assert.equal(pending.state,'loading');assert.equal(pending.busy,'true');assert.equal(pending.hidden,'hidden');
  assert.ok(pending.height>=160);assert.notEqual(pending.sweep,'none');assert.notEqual(pending.gradient,'none');
  assert.notEqual(await page.$eval(selector,card=>getComputedStyle(card).backgroundColor),'rgba(0, 0, 0, 0)','The image placeholder has a visible surface');
  for(const width of [320,390,430]){
    await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
    assert.ok(await page.$$eval('#turn-live .linger-artifact-image',nodes=>nodes.every(card=>card.scrollWidth<=card.clientWidth+1)));
  }
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.waitForFunction(()=>document.querySelector('#turn-live .linger-artifact-image').getAttribute('aria-busy')==='true');
  await page.screenshot({path:path.join(out,'loading-dark.png')});
  await page.evaluate(()=>{
    document.querySelectorAll('.linger-artifact-image').forEach(card=>card.getAnimations({subtree:true}).forEach(animation=>animation.playbackRate=.1));
    document.documentElement.dataset.theme='light';
  });
  await page.screenshot({path:path.join(out,'loading-light-slow-motion.png')});
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  assert.equal(await page.$eval(selector,card=>getComputedStyle(card.querySelector('.linger-artifact-image-placeholder'),'::before').animationName),'none');
  assert.equal(await page.$eval(selector,card=>getComputedStyle(card.querySelector('img')).transitionDuration),'0s');
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'no-preference'}]);
  await page.evaluate(()=>document.documentElement.dataset.theme='dark');
  await page.$eval('#turn-live .linger-artifact-link',node=>node.click());
  await page.waitForSelector('dialog .linger-artifact-image[data-state="loading"]');
  await page.evaluate(()=>window.closedImage=document.querySelector('dialog .linger-artifact-image'));
  await page.$eval('.linger-artifact-close',node=>node.click());
  assert.equal(images.get('a'.repeat(64)).reads,1,'Duplicate thumbnails and a pending dialog share one authenticated read');
  release('a');await state('ready');
  await page.waitForFunction(()=>[...document.querySelectorAll('#turn-live .linger-artifact-thumb')].every(img=>img.naturalWidth>0&&getComputedStyle(img).opacity==='1'));
  assert.equal(await page.evaluate(()=>closedImage.querySelector('img').hasAttribute('src')),false,'A closed dialog ignores late results');
  assert.equal(await page.$eval(selector,card=>card.getAttribute('aria-busy')),'false');
  assert.equal(await page.$eval(selector,card=>card.querySelector('.linger-artifact-image-placeholder').hidden),true);
  await page.screenshot({path:path.join(out,'loaded.png')});
  await page.$eval('#turn-live .linger-artifact-link',node=>node.click());
  await page.waitForFunction(()=>document.querySelector('dialog .linger-artifact-full-image')?.naturalWidth>0);
  await page.evaluate(()=>document.addEventListener('click',event=>{
    const anchor=event.target.closest('a[download]');if(anchor){event.preventDefault();window.downloadData=fetch(anchor.href).then(res=>res.arrayBuffer()).then(buffer=>Array.from(new Uint8Array(buffer)));}
  },{capture:true}));
  await page.$eval('.linger-artifact-download',node=>node.click());assert.deepEqual(await page.evaluate(()=>downloadData),[...png]);
  await page.$eval('.linger-artifact-full-image',node=>node.click());
  await page.waitForFunction(()=>!document.querySelector('.linger-artifact-dialog'));assert.equal(images.get('a'.repeat(64)).reads,1);

  images.get('b'.repeat(64)).mode='error';emit(link('b'));await state('error');
  assert.equal(await page.$eval(selector,card=>getComputedStyle(card.querySelector('img')).visibility),'hidden');
  assert.ok(await page.$eval('#turn-live .linger-artifact-link',node=>node.getAttribute('aria-label').includes('重新加载')));
  await page.screenshot({path:path.join(out,'retry.png')});
  images.get('b'.repeat(64)).mode='ok';await page.focus('#turn-live .linger-artifact-link');await page.keyboard.press('Enter');await state('ready');
  assert.equal(images.get('b'.repeat(64)).reads,2);assert.equal(await page.$('.linger-artifact-dialog'),null,'Inline retry stays at the image');

  images.get('c'.repeat(64)).mode='corrupt';emit(link('c'));await state('error');
  images.get('c'.repeat(64)).mode='ok';await page.$eval('#turn-live .linger-artifact-link',node=>node.click());await state('ready');
  assert.equal(images.get('c'.repeat(64)).reads,2,'Decode failure invalidates cached corrupt bytes before retry');

  // Advance only the image timeout, keeping unrelated phone polling unchanged.
  await page.evaluate(()=>window.fastImageTimeout=true);emit(link('d'));await state('error');
  await page.evaluate(()=>window.fastImageTimeout=false);
  for(let i=0;i<100&&images.get('d'.repeat(64)).pending.size;i++)await tick();
  assert.equal(images.get('d'.repeat(64)).pending.size,0,'Timeout aborts the actual image fetch');
  images.get('d'.repeat(64)).mode='ok';await page.$eval('#turn-live .linger-artifact-link',node=>node.click());await state('ready');
  assert.equal(images.get('d'.repeat(64)).reads,2);

  // A failed full-size preview offers its own retry and returns to the source.
  images.get('e'.repeat(64)).mode='error';emit(link('e'));await state('error');
  await page.evaluate(()=>lingerArtifacts.preview({id:'e'.repeat(64),name:'output-e.png'},document.querySelector('#turn-live .linger-artifact-link')));
  await page.waitForSelector('dialog .linger-artifact-image[data-state="error"]');
  const hit=await page.$eval('.linger-artifact-image-retry',node=>node.getBoundingClientRect().height);assert.ok(hit>=44);
  images.get('e'.repeat(64)).mode='ok';await page.$eval('.linger-artifact-image-retry',node=>node.click());
  await page.waitForFunction(()=>document.querySelector('dialog .linger-artifact-image')?.dataset.state==='ready');
  await page.keyboard.press('Escape');await page.waitForFunction(()=>!document.querySelector('.linger-artifact-dialog'));

  // A previous account's delayed response must neither paint nor evict the
  // current account's independent request for the same opaque content ID.
  emit(link('f'));await page.waitForFunction(()=>document.querySelector('#turn-live .linger-artifact-image')?.dataset.state==='loading');
  await until(()=>images.get('f'.repeat(64)).pending.size,'Old account image request starts');
  await page.evaluate(()=>{
    window.oldAccountImage=document.querySelector('#turn-live .linger-artifact-image');lingerArtifacts.resetAccount();
    oldAccountImage.closest('a').remove(); // The account owner tears down its source hosts.
  });
  host.emit([row('new-account-image',link('f'))]);
  await page.waitForSelector('#turn-live [data-step-id="new-account-image"]');
  await page.$eval('#turn-live [data-step-id="new-account-image"]',node=>node.scrollIntoView({block:'nearest'}));
  await until(()=>images.get('f'.repeat(64)).reads>=2,'New account starts a separate image request');
  const first=images.get('f'.repeat(64)).pending.values().next().value;
  images.get('f'.repeat(64)).pending.delete(first);respond(first,images.get('f'.repeat(64)),'error');
  await page.waitForFunction(()=>!window.oldAccountImage.isConnected);
  assert.equal(await page.$eval(selector,card=>card.dataset.state),'loading');
  release('f');await state('ready');
  assert.equal(await page.evaluate(()=>oldAccountImage.querySelector('img').hasAttribute('src')),false);

  // An observer-less browser must load immediately rather than leave alt text.
  const fallback=await browser.newPage();fallback.setDefaultTimeout(15000);
  await fallback.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await fallback.evaluateOnNewDocument(()=>{
    window.IntersectionObserver=undefined;
    const scope=JSON.stringify([location.origin,'fixture-user','turn-fixture']);
    localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1','chatgpt');
  });
  await fallback.goto('http://127.0.0.1:'+host.server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
  await fallback.waitForSelector('.session-item[data-session-id="'+host.sid+'"]');
  await fallback.$eval('.session-item[data-session-id="'+host.sid+'"]',node=>node.click());
  await fallback.waitForFunction(()=>document.querySelector('#turn-live .linger-artifact-image')?.dataset.state==='ready');
  await fallback.close();
  assert.deepEqual(host.errors,[]);
  console.log('PASS: shipped phone mirror hides broken images, animates loading, fits 320/390/430px and both themes, respects reduced motion, shares thumbnail/dialog reads, decodes before reveal, downloads exact bytes, retries network/decode/timeout failures, aborts timed-out fetches, isolates account resets/closed dialogs, and loads without IntersectionObserver.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  if(browser)await browser.close();for(const stream of host.streams)stream.end();host.server.closeAllConnections();
  await new Promise(resolve=>host.server.close(resolve));
});
