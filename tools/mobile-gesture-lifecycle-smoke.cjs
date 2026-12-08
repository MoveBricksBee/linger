// Native touch input against real phone assets and a private mock; no model calls.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const {spawn}=require('node:child_process');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const output=path.resolve(process.argv[2]||'output/mobile-gesture-audit-20261116/lifecycle');
const pause=ms=>new Promise(resolve=>setTimeout(resolve,ms));
(async()=>{
  const mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
  let browser,cdp,page;const stops=[],errors=[],checks=[],failures=[];
  const record=value=>{checks.push(value);fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({ok:false,checks,failures,pending:true,modelPromptsSent:0},null,2));console.log(JSON.stringify(value));};
  try{
    const origin=await new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error(log)),10000);mock.once('error',error=>{clearTimeout(timer);reject(error);});mock.stderr.on('data',b=>log+=b);mock.stdout.on('data',b=>{log+=b;const match=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(match){clearTimeout(timer);resolve(match[0]);}});});
    browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-features=OverscrollHistoryNavigation']});
    page=await browser.newPage();page.on('pageerror',error=>errors.push(error.message));page.on('request',request=>{if(new URL(request.url()).pathname==='/api/stop'&&request.method()==='POST')stops.push(JSON.parse(request.postData()));});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.evaluateOnNewDocument(()=>{
      if(location.protocol!=='http:')return;
      localStorage.setItem('linger.mobile.clientEngine.v1','cursor');
      let start;
      Object.defineProperty(window,'lingerStartMobile',{configurable:true,get:()=>start,set:run=>{start=async(...args)=>{const result=await run(...args);window.__gestureReady=true;return result;};}});
    });
    const marker='window.lingerStartMobile = async function (context) {';
    const source=fs.readFileSync(path.join(__dirname,'../src-tauri/src/mobile/web/app.js'),'utf8');assert.ok(source.includes(marker));
    await page.setRequestInterception(true);page.on('request',request=>{
      if(new URL(request.url()).pathname==='/app.js')request.respond({status:200,contentType:'text/javascript',body:source.replace(marker,marker+' globalThis.__gestureOpenSession=(id)=>context.hooks.openSession(id);')});else request.continue();
    });
    cdp=await page.createCDPSession();
    let touching=false;
    const touch=async(type,points=[])=>{if(type==='touchCancel'&&!touching)return;await cdp.send('Input.dispatchTouchEvent',{type,touchPoints:points.map(p=>({...p,radiusX:2,radiusY:2,force:1}))});touching=type==='touchStart'||type==='touchMove';};
    const load=async()=>{await touch('touchCancel');await page.goto('about:blank');await fetch(origin+'/mock/reset',{method:'POST'});await page.goto(origin+'/#k=mock',{waitUntil:'domcontentloaded'});await page.waitForSelector('.session-item');await page.waitForFunction(()=>window.__gestureReady&&document.getElementById('flight-overlay').hidden&&!document.getElementById('list-screen').hidden);stops.length=0;};
    const openChat=async()=>{await load();await page.evaluate(()=>__gestureOpenSession('s1'));await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden&&history.state?.view==='s1');};
    const chatState=()=>page.evaluate(()=>({open:!document.getElementById('chat-screen').hidden,transform:document.getElementById('chat-screen').style.transform,classes:document.getElementById('chat-screen').className,listClass:document.getElementById('list-screen').className}));
    fs.mkdirSync(output,{recursive:true});

    // A quick 70px pull followed by a pause is not a release-time fling.
    await openChat();await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);
    await touch('touchMove',[{id:1,x:42,y:420}]);await pause(20);await touch('touchMove',[{id:1,x:82,y:420}]);await pause(320);
    const heldSwipe=await chatState();await touch('touchEnd');await pause(360);const pausedSwipe=await chatState();
    if(!pausedSwipe.open)failures.push('A paused short swipe committed a stale fling');
    else assert.equal(pausedSwipe.transform,'','Paused short swipe clears its visual state');
    record({test:'paused short pull returns to the conversation',heldSwipe,result:pausedSwipe});

    // A genuinely recent fling still completes the same short pull.
    await openChat();await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);
    await touch('touchMove',[{id:1,x:42,y:420}]);await pause(20);await touch('touchMove',[{id:1,x:82,y:420}]);await touch('touchEnd');
    await page.waitForFunction(()=>document.getElementById('chat-screen').hidden);
    record({test:'fresh short fling returns to the list'});

    await openChat();await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);
    await touch('touchMove',[{id:1,x:172,y:420}]);await pause(320);await touch('touchEnd');
    await page.waitForFunction(()=>document.getElementById('chat-screen').hidden);
    record({test:'distance threshold still commits after a pause'});

    await openChat();await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);
    await touch('touchMove',[{id:1,x:82,y:420}]);await touch('touchCancel');await pause(350);
    assert.equal((await chatState()).open,true);assert.equal((await chatState()).transform,'');
    record({test:'native cancellation returns to the conversation without residue'});

    // A navigation can interrupt one settle while the next view starts another.
    // Its transitionend must never execute the previous view's commit callback.
    await openChat();await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);
    await touch('touchMove',[{id:1,x:82,y:420}]);await touch('touchEnd');
    await page.evaluate(()=>__gestureOpenSession('s3'));
    await page.waitForFunction(()=>history.state?.view==='s3');
    await touch('touchStart',[{id:1,x:12,y:420}]);await pause(20);await touch('touchMove',[{id:1,x:37,y:420}]);await touch('touchEnd');await pause(400);
    const interrupted={...await chatState(),view:await page.evaluate(()=>history.state?.view)};
    if(!interrupted.open||interrupted.view!=='s3')failures.push('An interrupted settle committed against the next conversation');
    record({test:'interrupted settle cannot close the next conversation',result:interrupted});

    const openHold=async()=>{await load();await page.$eval('#list-tools-trigger',node=>node.click());await page.waitForSelector('#list-tools[open]');await page.$eval('#list-tools',node=>Promise.all(node.getAnimations({subtree:true}).filter(a=>a.effect.getTiming().iterations!==Infinity).map(a=>a.finished.catch(()=>{}))));await page.waitForSelector('#stop-all-btn',{visible:true});return page.$eval('#stop-all-btn',node=>{const r=node.getBoundingClientRect();return{x:r.x+r.width/2,y:r.y+r.height/2};});};
    const first=await openHold();await touch('touchStart',[{id:1,...first}]);await pause(240);
    assert.equal(await page.$eval('#stop-all-btn',node=>node.hasAttribute('data-holding')),true);
    await page.screenshot({path:path.join(output,'hold-progress.png')});
    await touch('touchStart',[{id:1,...first},{id:2,x:24,y:710}]);await pause(850);
    const multi={requests:stops.slice(),holding:await page.$eval('#stop-all-btn',node=>node.hasAttribute('data-holding'))};
    await touch('touchCancel');
    if(multi.requests.length)failures.push('A second finger outside the held button did not cancel destructive confirmation');
    record({test:'second finger cancels destructive hold',result:multi});

    const same=await openHold();await touch('touchStart',[{id:1,x:same.x-15,y:same.y}]);await pause(240);
    await touch('touchStart',[{id:1,x:same.x-15,y:same.y},{id:2,x:same.x+15,y:same.y}]);await pause(1010);
    const sameTarget={requests:stops.slice(),holding:await page.$eval('#stop-all-btn',node=>node.hasAttribute('data-holding'))};await touch('touchCancel');
    if(sameTarget.requests.length)failures.push('A second finger on the same button restarted destructive confirmation');
    record({test:'second finger on the control also cancels',result:sameTarget});

    const single=await openHold();await touch('touchStart',[{id:1,...single}]);await pause(1010);
    await page.waitForFunction(()=>!document.querySelector('#stop-all-btn').disabled);await touch('touchEnd');await pause(150);
    assert.equal(stops.length,1,'A fresh single-finger hold confirms once, with no extra compatibility click');
    record({test:'fresh single-finger hold confirms exactly once'});
    assert.deepEqual(errors,[]);
    fs.writeFileSync(path.join(output,'result.json'),JSON.stringify({ok:!failures.length,checks,failures,modelPromptsSent:0,physicalPhoneTest:false},null,2));
    console.log(JSON.stringify({ok:!failures.length,checks,failures}));assert.deepEqual(failures,[]);
  }catch(error){console.error(JSON.stringify({errors,page:await page?.evaluate(()=>({ready:window.__gestureReady,text:document.body.innerText.slice(-600)})).catch(()=>null)}));throw error;}finally{
    if(cdp)await cdp.send('Input.dispatchTouchEvent',{type:'touchCancel',touchPoints:[]}).catch(()=>{});
    await browser?.close();if(mock.exitCode===null){mock.kill();await new Promise(resolve=>mock.once('exit',resolve));}
  }
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
