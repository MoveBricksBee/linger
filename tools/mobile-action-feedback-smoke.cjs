// Actual phone assets; delayed requests stay inside the local mock.
'use strict';
const assert=require('node:assert/strict'),path=require('node:path'),fs=require('node:fs');
const {spawn}=require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
(async()=>{
  const mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  let browser,pending,attempts=0;
  try{
    const origin=await new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error(log)),10000);mock.on('error',reject);mock.stdout.on('data',b=>{log+=b;const m=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(m){clearTimeout(timer);resolve(m[0]);}});});
    browser=await puppeteer.launch({executablePath:runtime.browserPath(),windowsHide:true,headless:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.setRequestInterception(true);
    page.on('request',req=>{if(new URL(req.url()).pathname==='/api/compose'){pending=req;attempts++;}else req.continue();});
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await page.waitForSelector('.group-head[data-group-key="c:/projects/shop-api"] .group-add');
    await page.$eval('.group-head[data-group-key="c:/projects/shop-api"] .group-add',n=>n.click());
    await page.waitForFunction(()=>!document.getElementById('compose-sheet').hidden&&!document.getElementById('compose-send').disabled);
    await page.type('#compose-text','手机加载反馈测试');
    if(process.env.LINGER_FEEDBACK_DEBUG){const debug=await page.createCDPSession();await debug.send('Debugger.enable');debug.on('Debugger.paused',async event=>{console.error('Caught phone exception',event.data?.description,event.callFrames.slice(0,3).map(frame=>frame.functionName+':'+frame.location.lineNumber));await debug.send('Debugger.resume');});await debug.send('Debugger.setPauseOnExceptions',{state:'all'});}
    await page.click('#compose-send');
    await page.waitForFunction(()=>document.getElementById('compose-send').getAttribute('aria-busy')==='true', {timeout:5000});
    for(const [width,height]of [[320,568],[390,844],[430,932],[844,390]]){
      await page.setViewport({width,height,isMobile:true,hasTouch:true});
      await page.waitForFunction(()=>document.getElementById('compose-sheet').getBoundingClientRect().bottom<=innerHeight+1);
      await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
      const layout=await page.evaluate(()=>{
        const btn=document.getElementById('compose-send'),status=document.getElementById('compose-status');
        const r=btn.getBoundingClientRect(),hit=document.elementFromPoint(r.x+r.width/2,r.y+r.height/2);
        return {r:r.toJSON(),viewport:[innerWidth,innerHeight],hit:hit===btn||btn.contains(hit),height:r.height,inside:r.left>=0&&r.right<=innerWidth&&r.bottom<=innerHeight,
          buttonOnly:!document.getElementById('compose-loading')&&status.hidden&&!status.textContent,label:btn.textContent,disabled:btn.disabled,
          spinner:getComputedStyle(btn,'::before').animationName,overflow:document.documentElement.scrollWidth>innerWidth};
      });
      assert(layout.hit&&layout.height>=44&&layout.inside&&layout.buttonOnly&&layout.label==='正在创建'&&layout.disabled&&!layout.overflow,JSON.stringify({width,height,layout}));
      assert.equal(layout.spinner,'linger-action-spin');
    }
    await page.$eval('#compose-send',n=>{n.click();n.click();});assert.equal(attempts,1);
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    assert.equal(await page.$eval('#compose-send',n=>getComputedStyle(n,'::before').animationName),'none');
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    const out=path.join(require('node:os').tmpdir(),'linger-mobile-action-feedback');fs.mkdirSync(out,{recursive:true});
    await page.screenshot({path:path.join(out,'loading.png')});
    await pending.respond({status:500,contentType:'application/json',body:JSON.stringify({ok:false,error:'fixture creation failed'})});
    await page.waitForFunction(()=>!document.getElementById('compose-send').disabled);
    assert.equal(await page.$eval('#compose-send',n=>n.getAttribute('aria-busy')),'false');
    assert.equal(await page.$eval('#compose-text',n=>n.value),'手机加载反馈测试');
    assert.equal(await page.$eval('#compose-status',n=>!n.hidden&&n.classList.contains('error')&&n.textContent==='fixture creation failed'),true);
    await page.click('#compose-send');
    await page.waitForFunction(()=>document.getElementById('compose-send').disabled);
    assert.equal(await page.$eval('#compose-status',n=>n.hidden&&!n.textContent),true,'Retry clears the previous error');
    while(attempts<2)await new Promise(r=>setTimeout(r,10));
    await pending.continue();
    await page.waitForFunction(()=>document.getElementById('compose-sheet').hidden);
    assert.equal(attempts,2);
    // A rejected notification request restores controls and permits retry.
    if (await page.$eval('#list-screen', node => node.hidden)) await page.$eval('#back-btn', node => node.click());
    await page.waitForSelector('#list-screen:not([hidden]) #mobile-account-entry', {visible:true});
    await page.evaluate(()=>{window.lingerPush.capability=()=> 'ready';window.lingerPush.keyChanged=()=>false;window.lingerPush.enable=()=>new Promise((resolve,reject)=>window.rejectPush=reject);});
    await page.click('#mobile-account-entry');
    await page.waitForSelector('#mobile-account-panel[open] #alerts-btn', {visible:true});
    await page.click('#alerts-btn');
    await page.waitForSelector('#alerts-enable:not([hidden])');
    await page.$eval('#alerts-enable',n=>n.click());
    assert.equal(await page.$eval('#alerts-enable',n=>n.disabled&&n.getAttribute('aria-busy')==='true'),true);
    await page.evaluate(()=>rejectPush(Error('fixture offline')));
    await page.waitForFunction(()=>!document.getElementById('alerts-enable').disabled);
    assert.equal(await page.$eval('#alerts-enable',n=>n.textContent),'开启锁屏提醒');
    assert.equal(await page.$eval('#alerts-enable',n=>n.getAttribute('aria-busy')),'false');
    await page.waitForSelector('#mobile-account-panel .linger-notice[data-state="open"]');
    assert.match(await page.$eval('#mobile-account-panel .linger-notice-message', n => n.textContent), /fixture offline/);
    assert.deepEqual(errors,[]);
    console.log('PASS phone loading: 320/390/430/landscape, button-only progress, reachable button, duplicate prevention, reduced motion, failed draft recovery/retry, notification failure recovery. Screenshot: '+out);
  }catch(error){
    if(browser){const pages=await browser.pages();const active=pages.at(-1);if(active)console.error('Phone feedback diagnostics',{attempts,pending:pending?.url(),...await active.evaluate(()=>({errors:document.querySelector('#compose-status')?.textContent,button:document.querySelector('#compose-send')?.outerHTML,input:document.querySelector('#compose-text')?.value,detail:document.querySelector('.linger-feedback-detail')?.textContent}))});}
    throw error;
  }finally{if(browser)await browser.close();mock.kill();}
})().catch(e=>{console.error(e);process.exitCode=1;});
