// Navigation, failed reads and real CSS safe-area env regression on phone assets.
'use strict';
const assert=require('node:assert/strict'), fs=require('node:fs'), path=require('node:path');
const {spawn}=require('node:child_process');
const runtime=require('./decision-test-runtime.cjs');
const puppeteer=runtime.puppeteer();
const outArg=process.argv.slice(2).find(arg=>!arg.startsWith('--'));
const out=outArg&&path.resolve(outArg);if(out)fs.mkdirSync(out,{recursive:true});
const pause=ms=>new Promise(r=>setTimeout(r,ms));
(async()=>{
 const mock=spawn(process.execPath,[path.join(__dirname,'mobile-ui-mock.cjs')],{env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe']});
 let browser;const errors=[],results=[];
 try{
  const origin=await new Promise((resolve,reject)=>{let log='';const timer=setTimeout(()=>reject(Error(log)),10000);mock.once('error',reject);mock.stderr.on('data',b=>log+=b);mock.stdout.on('data',b=>{log+=b;const m=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(m){clearTimeout(timer);resolve(m[0])}})});
  const post=(route,body)=>fetch(origin+route,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)}).then(r=>r.json());
  await post('/mock/quick',{pending:false,mode:'ok',updatedAt:10,commands:[{id:'c_1',text:'缓存中的原指令'}]});
  browser=await puppeteer.launch({executablePath:runtime.browserPath(),windowsHide:true,headless:true,args:['--no-first-run','--disable-gpu','--disable-features=OverscrollHistoryNavigation']});
  const page=await browser.newPage();page.setDefaultTimeout(7000);page.on('pageerror',e=>errors.push(e.message));
  await page.evaluateOnNewDocument(()=>{
   const Native=window.EventSource;window.__fixtureSources=[];
   window.EventSource=class extends Native{constructor(...args){super(...args);window.__fixtureSources.push(this)}};
   // Exercise the account-scoped navigation entry, after notification ownership checks.
   let startMobile;
   Object.defineProperty(window,'lingerStartMobile',{configurable:true,get:()=>startMobile,set:fn=>{
    startMobile=async context=>{const result=await fn(context);window.__fixtureOpenSession=id=>context.hooks.openSession(id);return result;};
   }});
  });
  let failReads=true,quickPosts=0;
  await page.setRequestInterception(true);
  page.on('request',r=>{
   if(new URL(r.url()).pathname==='/api/quick-commands'){
    if(r.method()==='POST')quickPosts++;
    if(r.method()==='GET'&&failReads)return r.respond({status:503,contentType:'application/json',body:'{"ok":false}'});
   }
   return r.continue();
  });
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
  await page.goto(origin+'/#k=mock',{waitUntil:'domcontentloaded'});await page.waitForSelector('.session-item');
  const tap=async s=>{
   // ResizeObserver repositions composer popovers after async status updates.
   // Wait for the actual hit target before sending a physical touch.
   const point=await page.waitForFunction(s=>{const e=document.querySelector(s);if(!e)return false;const r=e.getBoundingClientRect(),x=r.x+r.width/2,y=r.y+r.height/2,hit=document.elementFromPoint(x,y);return !e.closest('[hidden]')&&!e.disabled&&r.width>0&&r.height>0&&(hit===e||e.contains(hit))?{x,y}:false},{},s);
   const p=await point.jsonValue();await point.dispose();await page.touchscreen.tap(p.x,p.y);
  };
  const shot=async name=>{if(out)await page.screenshot({path:path.join(out,name+'.png')})};
  if(process.argv.includes('--reply-sounds')){
   await page.setViewport({width:320,height:650,isMobile:true,hasTouch:true});
   const openSounds=async()=>{
    await page.$eval('#mobile-account-entry',n=>n.click());
    await page.waitForSelector('#mobile-account-panel[open] #alerts-btn',{visible:true});
    await page.$eval('#alerts-btn',n=>n.click());
    await page.waitForSelector('#alerts-sheet:not([hidden])',{visible:true});
   };
   await openSounds();
   const tone='.alerts-sound-profile select', preview='.alerts-sound-profile button';
   await page.waitForSelector(tone,{visible:true});
   assert.deepEqual(await page.$$eval(tone+' option',rows=>rows.map(n=>n.textContent)),['默认双音','清露','木铃','微风']);
   for(const item of [tone,preview])assert.ok(await page.$eval(item,n=>{
    const r=n.getBoundingClientRect();return r.height>=44&&r.left>=0&&r.right<=innerWidth;
   }));
   await page.evaluate(()=>{
    window.__testPlayback=[];
    HTMLMediaElement.prototype.play=function(){window.__testPlayback.push({muted:this.muted,url:this.src});return Promise.resolve();};
    HTMLMediaElement.prototype.pause=function(){};
   });
   await page.select(tone,'breeze');
   assert.equal(await page.evaluate(()=>window.__testPlayback.length),0);
   assert.equal(await page.evaluate(()=>localStorage.getItem('linger.mobile.sound.profile.v1')),'breeze');
   await tap(preview);
   const plays=await page.evaluate(()=>window.__testPlayback);
   assert.equal(plays.length,1);assert.equal(plays[0].muted,false);assert.match(plays[0].url,/^blob:/);
   await shot('phone-sounds-320');
   await page.reload({waitUntil:'domcontentloaded'});await page.waitForSelector('.session-item');
   await openSounds();
   assert.equal(await page.$eval(tone,n=>n.value),'breeze');
   assert.deepEqual(errors,[]);
   console.log('Mobile sound settings passed: 320px, four profiles, silent selection, one preview, persisted.');
   return;
  }
  const chat=async()=>{
   await page.$eval('#status-filter [data-status="waitingUser"]',el=>{if(!el.classList.contains('on'))el.click();});
   await tap('.session-item[data-session-id="s1"]');await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
  };
  const back=()=>page.evaluate(()=>history.back());
  await chat();
  await tap('#busy-btn');assert.equal(await page.evaluate(()=>history.state.busySheet),true);
  await back();await page.waitForFunction(()=>document.getElementById('busy-sheet').hidden&&!document.getElementById('chat-screen').hidden&&!history.state.busySheet);
  assert.equal(await page.evaluate(()=>history.state.view),'s1','First back dismisses settings, keeps session');
  await back();await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
  await page.evaluate(()=>history.forward());await page.waitForFunction(()=>!document.getElementById('chat-screen').hidden);
  await page.evaluate(()=>history.forward());await page.waitForFunction(()=>!document.getElementById('busy-sheet').hidden);
  await page.$eval('#busy-close',e=>{e.click();e.click()});
  await page.waitForFunction(()=>!history.state?.busySheet&&document.getElementById('busy-sheet').hidden);
  assert.equal(await page.$eval('#chat-screen',e=>e.hidden),false,'Double close does not navigate twice');
  await tap('#busy-btn');
  await page.evaluate(()=>window.__fixtureOpenSession('s3'));
  await page.waitForFunction(()=>history.state?.view==='s3'&&document.getElementById('busy-sheet').hidden);
  await back();await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
  assert.equal(await page.evaluate(()=>history.state?.view??null),null,'Notification switch removes the settings layer, back returns to list');
  await chat();await tap('#busy-btn');
  await page.evaluate(()=>{document.getElementById('busy-close').click();document.getElementById('back-btn').click()});
  await page.waitForFunction(()=>!document.getElementById('list-screen').hidden);
  assert.equal(await page.evaluate(()=>location.pathname),'/','Close then immediate back cannot leave the app');
  results.push({navigation:'back/forward/double-close/notification-switch',passed:true});
  await chat();
  assert.equal(await page.$eval('#input',e=>e.enterKeyHint),'enter');
  await page.focus('#input');await page.keyboard.type('保留换行');await page.keyboard.press('Enter');
  assert.equal(await page.$eval('#input',e=>e.value),'保留换行\n');await page.$eval('#input',e=>{e.value='';e.dispatchEvent(new Event('input',{bubbles:true}))});

  await tap('#cmd-btn');await page.waitForSelector('#cmd-read-status:not([hidden])');
  assert.equal(await page.$('.cmd-empty'),null,'HTTP failure is not an empty result');
  assert.equal(await page.$eval('#cmd-add',e=>e.hidden),true,'Cold failed reads cannot create from an empty revision');
  await shot('cold-read-failure');failReads=false;await tap('#cmd-retry');
  await page.waitForFunction(()=>document.getElementById('cmd-read-status').hidden&&document.querySelector('.cmd-row [data-act="edit"]')?.disabled===false);
  await tap('#cmd-close');failReads=true;await tap('#cmd-btn');
  await page.waitForSelector('#cmd-read-status:not([hidden])');
  assert.equal(await page.$eval('.cmd-row .cmd-send',e=>e.textContent),'缓存中的原指令');
  assert.equal(await page.$eval('.cmd-row [data-act="edit"]',e=>e.disabled),true,'Cached failure stays read-only');
  assert.equal(quickPosts,0);
  failReads=false;await tap('#cmd-retry');await page.waitForFunction(()=>document.querySelector('.cmd-row [data-act="edit"]').disabled===false);
  await tap('.cmd-row [data-act="edit"]');
  await page.$eval('#cmd-text',e=>{e.value='正在编辑的草稿';e.dispatchEvent(new Event('input',{bubbles:true}))});
  failReads=true;await post('/mock/quick',{rev:'bump'});await page.waitForSelector('#cmd-read-status:not([hidden])');
  assert.equal(await page.$eval('#cmd-text',e=>e.value),'正在编辑的草稿','Failed refresh preserves the draft');
  assert.equal(await page.$eval('#cmd-save',e=>e.disabled),true);
  await page.setViewport({width:320,height:320,isMobile:true,hasTouch:true});await pause(80);
  assert.equal(await page.$eval('#cmd-cancel',e=>{const r=e.getBoundingClientRect();return r.top>=0&&r.bottom<=visualViewport.height}),true,'Small failed editor keeps cancel visible');
  await shot('draft-refresh-failure');failReads=false;await tap('#cmd-retry');
  await page.waitForFunction(()=>!document.getElementById('cmd-save').disabled);
  await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});await pause(80);
  assert.equal(await page.$eval('#cmd-text',e=>e.value),'正在编辑的草稿','Retry preserves the draft');
  await tap('#cmd-save');await page.waitForFunction(()=>document.querySelector('.cmd-send')?.textContent==='正在编辑的草稿');
  assert.equal(quickPosts,1);await tap('#cmd-close');
  results.push({failedReads:'cold/cache/draft/retry/save',passed:true});

  const cdp=await page.createCDPSession();
  const inside=async(selectors,left,right,width)=>{
   const rects=await page.evaluate(selectors=>selectors.map(s=>{const e=document.querySelector(s),r=e.getBoundingClientRect();return{s,left:r.left,right:r.right,width:r.width}}),selectors);
   for(const r of rects)assert.ok(r.width>0&&r.left>=left-.5&&r.right<=width-right+.5,JSON.stringify(r));
  };
  for(const [width,height,left,right] of [[844,390,44,44],[844,390,44,0],[390,844,0,0]]){
   await page.setViewport({width,height,isMobile:true,hasTouch:true});
   await cdp.send('Emulation.setSafeAreaInsetsOverride',{insets:{left,right,top:0,bottom:21}});await pause(100);
   await inside(['#back-btn','#attach-btn','#input','#send-btn','#messages'],left,right,width);
   await tap('#busy-btn');await inside(['#busy-close','#busy-note','.busy-body'],left,right,width);
   await tap('#busy-close');await page.waitForFunction(()=>!history.state?.busySheet);
   await tap('#model-peek');await page.waitForSelector('#session-model-sheet:not([hidden])');
   await inside(['#session-model-close','#session-model-body'],left,right,width);await tap('#session-model-close');
   await page.waitForFunction(()=>document.getElementById('session-model-sheet').hidden);
   if(left){
    // The edge is relative to the safe content area; the fixed swipe layer must retain insets.
    // Pick the reading pane: a fixed y can land on a horizontally scrolling
    // followup button, where navigation gestures are intentionally disabled.
    const swipeY=await page.$eval('#messages',e=>{const r=e.getBoundingClientRect();return r.top+r.height/2});
    await page.touchscreen.touchStart(left+8,swipeY);
    for(let i=1;i<=8;i++){await page.touchscreen.touchMove(left+8+i*40,swipeY);await pause(16)}
    assert.equal(await page.$eval('#chat-screen',e=>e.classList.contains('swiping')),true,'Safe-area edge gesture still starts');
    const padding=await page.$eval('#chat-screen',e=>parseFloat(getComputedStyle(e).paddingLeft));
    assert.equal(padding,left,'Fixed swipe layer keeps safe padding');
    await page.touchscreen.touchEnd();await page.waitForFunction(()=>!document.getElementById('list-screen').hidden&&document.getElementById('chat-screen').hidden);
   }else{await tap('#back-btn');await page.waitForFunction(()=>!document.getElementById('list-screen').hidden)}
   await inside(['#search','.brand','.group-head'],left,right,width);
   await page.evaluate(async()=>{
    const frame=await fetch('/api/state?k=mock').then(r=>r.json());
    frame.accountQuota={percent:33,email:'very-long-fixture-account-'.repeat(30),plan:'fixture',error:'quota fixture detail '.repeat(150)};
    for(const source of window.__fixtureSources)if(source.readyState!==2)source.dispatchEvent(new MessageEvent('state',{data:JSON.stringify(frame)}));
   });
   await page.waitForSelector('#quota-bar:not([hidden]) .quota-icon');await tap('#quota-bar .quota-icon');
   await inside(['.quota-pop'],left,right,width);
   const pop=await page.$eval('.quota-pop',e=>{const r=e.getBoundingClientRect();return{top:r.top,bottom:r.bottom,height:visualViewport.height}});
   assert.ok(pop.top>=0&&pop.bottom<=pop.height+1,'Long quota details fit visual viewport');
   await tap('#quota-bar .quota-icon');
   await tap('#mobile-account-entry');await tap('#alerts-btn');await inside(['#account-menu-back','.alerts-body'],left,right,width);
   await tap('#account-menu-back');await page.waitForFunction(()=>document.getElementById('alerts-sheet').hidden);
   await tap('#theme-btn');await inside(['#account-menu-back','.theme-options'],left,right,width);
   await tap('#account-menu-back');await page.waitForFunction(()=>document.getElementById('theme-sheet').hidden);
   await page.keyboard.press('Escape');await page.waitForFunction(()=>!document.getElementById('mobile-account-panel').open);
   await shot('safe-area-'+width+'-'+left+'-'+right);await chat();
   results.push({safeArea:{width,height,left,right},passed:true});
  }
  assert.deepEqual(errors,[]);
  if(out)fs.writeFileSync(path.join(out,'results.json'),JSON.stringify({results,errors},null,2));
  console.log('Mobile navigation/state passed: settings history, notification switching, HTTP failure/retry/cache/draft, Enter hint, symmetric/asymmetric safe areas, fixed swipe layers, sheets.');
 }finally{if(browser)await browser.close();mock.kill()}
})().catch(e=>{console.error(e);process.exitCode=1});
