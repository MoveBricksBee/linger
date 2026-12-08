// Mobile history and status/project navigation with isolated HTTP/SSE fixtures.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const {spawn} = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const historyKey = 'linger.mobile.clientLastSession.v1';
(async()=>{
  const mock = spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{
    env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0',LINGER_MOBILE_NAVIGATION_FIXTURE:'1'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  let browser;
  try {
    const origin = await new Promise((resolve,reject)=>{
      let log='';const timer=setTimeout(()=>reject(Error(log||'Mock startup timed out')),10000);
      mock.once('error',error=>{clearTimeout(timer);reject(error);});
      mock.stderr.on('data',chunk=>log+=chunk);
      mock.stdout.on('data',chunk=>{log+=chunk;const found=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(found){clearTimeout(timer);resolve(found[0]);}});
    });
    browser=await puppeteer.launch({executablePath:runtime.browserPath(),headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
    const page=await browser.newPage(),errors=[],sends=[];
    page.on('pageerror',error=>errors.push(error.message));
    page.on('request',request=>{if(/\/api\/(reply|send|create)(?:\?|$)/.test(request.url()))sends.push(request.url());});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true,deviceScaleFactor:2});
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await page.waitForSelector('#engine-more');
    const pref = key => page.evaluate(key=>{
      const name=Object.keys(localStorage).find(name=>name===key||name.endsWith('.'+key));
      return name ? localStorage.getItem(name) : null;
    },key);
    const setPref = (key,value) => page.evaluate(({key,value})=>{
      const name=Object.keys(localStorage).find(name=>name===key||name.endsWith('.'+key))||key;
      localStorage.setItem(name,value);
    },{key,value});
    const filter=async value=>{
      await page.$eval('#status-filter [data-status="'+value+'"]',el=>el.click());
      await page.waitForFunction(value=>document.querySelector('#status-filter .on')?.dataset.status===value,{},value);
    };
    const back=async()=>{
      if(await page.$eval('#chat-screen',el=>!el.hidden))await page.touchscreen.tap(...await page.$eval('#back-btn',el=>{const r=el.getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2];}));
      await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
    };
    const pick=async engine=>{
      await back();
      await page.click('#engine-more');
      await page.click('#engine-more-menu [data-engine="'+engine+'"]');
      await page.waitForFunction(engine=>document.querySelector('#engine-filter [data-engine]')?.dataset.engine===engine,{},engine);
    };
    const open=async(id,expected)=>{
      await back();await filter('all');
      // Ensure the source project is accessible before selecting an arbitrary fixture.
      await page.$$eval('#session-list .group-head.collapsed',heads=>heads.forEach(head=>head.click()));
      await page.waitForSelector('#session-list .session-item[data-session-id="'+id+'"]');
      await page.$eval('#session-list .session-item[data-session-id="'+id+'"]',el=>el.click());
      await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
      await page.waitForFunction(expected=>document.querySelector('#status-filter .on')?.dataset.status===expected,{},expected);
    };
    const located=async(id,expected)=>{
      await back();
      await page.waitForFunction(({id,expected})=>{
        const list=document.getElementById('session-list'),row=list.querySelector('.swipe-wrap[data-session-id="'+id+'"]');
        if(!row||document.querySelector('#status-filter .on')?.dataset.status!==expected)return false;
        if(list.getAnimations({subtree:true}).some(a=>a.id.startsWith('linger-group-')))return false;
        let head=row.previousElementSibling;
        while(head&&!head.classList.contains('group-head'))head=head.previousElementSibling;
        const box=list.getBoundingClientRect(),r=row.getBoundingClientRect();
        const flat=document.querySelector('#engine-filter [data-engine]')?.dataset.engine==='grok-bot';
        return (flat||head&&!head.classList.contains('collapsed'))&&r.top>=box.top+(head?.getBoundingClientRect().height||0)-1&&r.bottom<=box.bottom+1;
      },{timeout:10000},{id,expected});
    };
    await open('cursor-offline','offline');
    await located('cursor-offline','offline');
    assert.equal(JSON.parse(await pref(historyKey)).cursor,'cursor-offline');
    await page.$eval('#session-list .group-head[data-group-key="c:/navigation/z-cursor"]',el=>el.click());
    await page.waitForSelector('#session-list .group-head.collapsed[data-group-key="c:/navigation/z-cursor"]');
    for(const engine of ['grok','grok-bot','chatgpt','claude','kiro','antigravity']){
      await pick(engine);
      const id=engine==='grok-bot'?'grokbot-offline':engine+'-offline';
      await open(id,'offline');
      await located(id,'offline');
      await pick('cursor');
      await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
      assert.equal(await page.$eval('#chat-title',el=>el.textContent),'cursor-offline','Client switch restores remembered conversation');
      await located('cursor-offline','offline');
    }
    // Returning reveals an off-screen session below a long earlier project.
    await open('cursor-waitingUser','waitingUser');
    await located('cursor-waitingUser','waitingUser');
    await open('cursor-replying','replying');
    await located('cursor-replying','replying');
    await open('cursor-idle','all');
    await located('cursor-idle','all');
    await open('cursor-offline','offline');await back();
    // An unread reply in another conversation must not replace the remembered one.
    await page.evaluate(()=>fetch('/mock/turn',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({sessionId:'cursor-waitingUser'})}));
    await pick('chatgpt');await back();
    await pick('cursor');
    assert.equal(await page.$eval('#chat-title',el=>el.textContent),'cursor-offline');
    await back();
    const saved=JSON.parse(await pref(historyKey));
    assert.equal(Object.keys(saved).length,7,'Seven clients have independent remembered conversations');
    await page.reload({waitUntil:'networkidle2'});
    await located('cursor-offline','offline');
    assert.equal(JSON.parse(await pref(historyKey)).cursor,'cursor-offline','History survives reload');
    await filter('all');
    await page.$eval('#session-list',el=>el.scrollTop=100);
    await page.evaluate(()=>fetch('/mock/connection',{method:'POST',headers:{'content-type':'application/json'},body:'{"bridgeConnected":true,"cdpConnected":true}'}));
    assert.equal(await page.$eval('#status-filter .on',el=>el.dataset.status),'all','Live frames preserve manually selected filter');
    // A reply notification must override memory and route across clients.
    await pick('chatgpt');
    await page.evaluate(()=>fetch('/mock/turn',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({sessionId:'claude-replying'})}));
    await page.waitForSelector('#turn-notice.show');
    await page.click('#turn-notice');
    await page.waitForFunction(()=>document.getElementById('chat-title').textContent==='claude-replying');
    assert.equal(await page.$eval('#chat-title',el=>el.textContent),'claude-replying');
    await located('claude-replying','waitingUser');
    // Corrupt and wrong-client saved IDs are ignored when finding a switch target.
    await setPref(historyKey,JSON.stringify({cursor:'claude-replying',grok:42,unknown:'x'}));
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await pick('cursor');
    await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
    assert.notEqual(await page.$eval('#chat-title',el=>el.textContent),'claude-replying');
    await back();
    const out=path.resolve(__dirname,'../.linger-recon/client-session-history');fs.mkdirSync(out,{recursive:true});
    await page.screenshot({path:path.join(out,'mobile-state-project.png'),captureBeyondViewport:false});
    assert.deepEqual(errors,[]);assert.deepEqual(sends,[]);
    console.log('PASS: mobile seven-client history, status/project routing, touch return, off-screen targets, idle-online, reload, unread priority, cross-client notification and malformed records; no prompts sent.');
  }finally{
    if(browser)await browser.close();
    if(mock.exitCode===null){mock.kill();await new Promise(resolve=>mock.once('exit',resolve));}
  }
})().catch(error=>{console.error(error);process.exitCode=1;});
