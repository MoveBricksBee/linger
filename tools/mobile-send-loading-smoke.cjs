// Chat send loader regression using actual phone assets and isolated requests.
'use strict';
const assert=require('node:assert/strict'),path=require('node:path'),fs=require('node:fs');
const cp=require('node:child_process'), spawn=cp.spawn;
cp.spawn=(command,args,options)=>spawn(command,args,{...options,windowsHide:true});
require('node:module').syncBuiltinESMExports();
const runtime=require('./decision-test-runtime.cjs');
const puppeteer=runtime.puppeteer();
(async()=>{
  const executablePath=runtime.browserPath();
  const mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  const mockClosed=new Promise(resolve=>mock.once('close',resolve));
  let browser,replyPending,replyAttempts=0;
  try{
    const origin=await new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error(log)),10000);mock.on('error',reject);mock.stdout.on('data',b=>{log+=b;const m=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(m){clearTimeout(timer);resolve(m[0]);}});});
    browser=await puppeteer.launch({executablePath,headless:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
    page.setDefaultTimeout(10000);
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.setRequestInterception(true);
    page.on('request',req=>{const route=new URL(req.url()).pathname;if(route==='/api/reply'){replyPending=req;replyAttempts++;}else req.continue();});
    await page.evaluateOnNewDocument(()=>{
      const prefix = 'linger.partition.' + JSON.stringify([location.origin, 'mock-user', 'mock-workspace']) + '.';
      localStorage.setItem(prefix + 'linger.mobile.clientEngine.v1', 'cursor');
      localStorage.setItem(prefix + 'linger.mobile.statusFilter.v1', 'all');
      let start;
      Object.defineProperty(window,'lingerStartMobile',{configurable:true,get:()=>start,
        set:fn=>{start=ctx=>{window.__testContext=ctx;return fn(ctx);};}});
    });
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await page.waitForSelector('.session-item[data-session-id="s1"]');
    await page.$eval('.session-item[data-session-id="s1"]',n=>n.click());
    await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    // Hold durable preparation and the actual request separately: each phase
    // must render exactly one loader, even when both feedback systems are active.
    const out=fs.mkdtempSync(path.join(require('node:os').tmpdir(),'linger-mobile-send-loading-'));
    for(const outcome of ['accepted','failed','queued']){
      await page.$eval('#input',(el,text)=>{el.value=text;el.dispatchEvent(new Event('input',{bubbles:true}));},'single loader '+outcome);
      await page.waitForFunction(()=>!document.getElementById('send-btn').disabled);
      await page.evaluate(()=>{
        const original=window.__testContext.prepareSubmission;
        window.__testContext.prepareSubmission=async body=>{
          window.__testContext.prepareSubmission=original;
          const id=await original(body);
          await new Promise(resolve=>window.__releasePreparation=resolve);
          return id;
        };
      });
      const before=replyAttempts;
      await page.click('#send-btn');
      await page.waitForFunction(()=>typeof window.__releasePreparation==='function');
      assert.equal(await page.$eval('#send-btn',el=>el.disabled&&el.getAttribute('aria-busy')==='true'&&el.dataset.sendProgress==='sending'&&el.querySelector('.spinner').getClientRects().length>0&&!el.dataset.lingerSend),true,'Durable submission preparation starts sending feedback');
      await page.evaluate(()=>{window.__releasePreparation();delete window.__releasePreparation;});
      await page.waitForFunction(()=>document.getElementById('send-btn').dataset.lingerSend==='pending');
      for(const [width,height]of [[320,568],[390,844],[430,932],[844,390]]){
        await page.setViewport({width,height,isMobile:true,hasTouch:true});
        const state=await page.$eval('#send-btn',el=>({
          disabled:el.disabled,busy:el.getAttribute('aria-busy'),
          label:el.innerText,
          visibleSpinners:[...el.querySelectorAll('.spinner')].filter(n=>n.getClientRects().length>0).length,
          overlay:getComputedStyle(el,'::after').content,
        }));
        assert.deepEqual(state,{disabled:true,busy:'true',label:'发送中…',visibleSpinners:1,overlay:'none'},'The send label and one loader are visible at '+width+'px');
      }
      await page.$eval('#send-btn',el=>{el.click();el.click();});
      assert.equal(replyAttempts,before+1,'Pending send blocks duplicate taps');
      await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
      assert.equal(await page.$eval('#send-btn > .spinner',el=>getComputedStyle(el).animationName),'none');
      await page.emulateMediaFeatures([]);
      await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
      if(outcome==='accepted')await page.screenshot({path:path.join(out,'chat-single-loader.png')});
      const result=outcome==='failed'?{ok:false,deliveryRejected:true,error:'fixture rejected'}:{ok:true,[outcome]:true};
      await replyPending.respond({status:200,contentType:'application/json',body:JSON.stringify(result)});
      await page.waitForFunction(()=>{
        const el=document.getElementById('send-btn');return el.getAttribute('aria-busy')==='false'&&!el.dataset.lingerSend;
      });
      assert.deepEqual(await page.$eval('#send-btn',el=>({label:el.innerText,progress:el.hasAttribute('data-send-progress'),spinners:el.querySelectorAll('.spinner').length})),
        {label:'发送',progress:false,spinners:0},'Completion clears send progress');
      if (outcome === 'failed') assert.equal(await page.$eval('#input',el=>el.value),'single loader failed');
    }
    assert.deepEqual(errors,[]);
    console.log('PASS chat send loading: one loader during preparation/send; accepted, failed and queued cleanup; duplicate prevention; reduced motion; 320/390/430/landscape. Screenshot: '+out);
  }finally{
    try { await browser?.close(); }
    finally {
      if (mock.exitCode === null && mock.signalCode === null) mock.kill();
      await mockClosed;
    }
  }
})().catch(e=>{console.error(e);process.exitCode=1;});
