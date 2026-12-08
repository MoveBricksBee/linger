// Shipped phone UI: touch geometry, reversible panels, empty-state recovery and
// hold confirmation against an isolated mock. Never attaches to a real client.
'use strict';
const assert = require('node:assert/strict'), path = require('node:path');
const {spawn} = require('node:child_process');
const runtime = require('./decision-test-runtime.cjs');
const puppeteer = runtime.puppeteer();
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  const mock = spawn(process.execPath, [path.join(__dirname,'mobile-ui-mock.cjs')], {
    env:{...process.env,LINGER_MOBILE_MOCK_PORT:'0'},windowsHide:true,stdio:['ignore','pipe','pipe'],
  });
  let browser;
  try {
    const origin = await new Promise((resolve,reject) => {
      let log=''; const timer=setTimeout(()=>reject(Error('Mock startup: '+log)),10000);
      mock.on('error',reject);mock.stderr.on('data',b=>log+=b);
      mock.stdout.on('data',b=>{log+=b;const match=log.match(/http:\/\/127\.0\.0\.1:\d+/);if(match){clearTimeout(timer);resolve(match[0]);}});
    });
    browser = await puppeteer.launch({executablePath:runtime.browserPath(),headless:true,windowsHide:true,args:['--no-first-run','--disable-gpu']});
    const page = await browser.newPage(), errors=[], stops=[];
    page.on('pageerror',e=>errors.push(e.message));
    page.on('request',req=>{if(new URL(req.url()).pathname==='/api/stop')stops.push(JSON.parse(req.postData()));});
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.goto(origin+'/#k=mock',{waitUntil:'networkidle2'});
    await page.waitForSelector('.session-item');
    await page.$eval('#search',el=>{el.value='missing-title';el.dispatchEvent(new Event('input'));});
    assert.equal(await page.$eval('#session-list',el=>getComputedStyle(el).display),'none','Empty state owns the available list space');
    await page.click('#empty-clear');
    assert.equal(await page.$eval('#search',el=>el.value),'');
    assert.equal(await page.$eval('#list-empty',el=>el.hidden),true);
    await page.$eval('.session-item[data-session-id="s1"]',el=>el.click());
    await page.waitForSelector('#chat-screen:not([hidden])');
    for(const width of [320,390,430]) {
      await page.setViewport({width,height:844,isMobile:true,hasTouch:true});
      const geometry = await page.evaluate(() => {
        const controls=[...document.querySelectorAll('#back-btn,#attach-btn,#cmd-btn,#send-btn,.followup')];
        return controls.map(el=>{const r=el.getBoundingClientRect();return {id:el.id,w:r.width,h:r.height,right:r.right,left:r.left};});
      });
      assert(geometry.every(r=>r.w>=44&&r.h>=44&&(!r.id||(r.left>=0&&r.right<=width))),JSON.stringify({width,geometry}));
      assert(await page.$eval('#followups',el=>{
        const last=el.querySelector('.followup:last-child'); if(!last)return true;
        el.scrollLeft=el.scrollWidth;
        const box=el.getBoundingClientRect(),r=last.getBoundingClientRect();
        return box.left>=0&&box.right<=innerWidth&&r.left>=box.left&&r.right<=box.right+1;
      }),'All horizontally scrolled followups remain reachable');
    }
    await page.setViewport({width:390,height:844,isMobile:true,hasTouch:true});
    await page.$eval('#back-btn',el=>el.click());
    const openCompose = () => page.$eval('.group-add',el=>el.click());
    await openCompose();
    await page.waitForFunction(()=>document.getElementById('compose-sheet').dataset.panelState==='open');
    await page.click('#compose-close');
    assert.equal(await page.$eval('#compose-sheet',el=>el.inert),true);
    await openCompose();
    await page.waitForFunction(()=>document.getElementById('compose-sheet').dataset.panelState==='open');
    assert.equal(await page.$eval('#compose-sheet',el=>el.hidden||el.inert),false,'Reopen cancels stale hide');
    await page.click('#compose-close');await page.waitForFunction(()=>document.getElementById('compose-sheet').hidden);
    await page.click('#list-tools-trigger');
    await page.click('#stop-all-btn');await sleep(950);
    assert.equal(stops.length,0,'Short pointer click does not confirm a global stop');
    const point=await page.$eval('#stop-all-btn',el=>{const r=el.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2};});
    await page.mouse.move(point.x,point.y);await page.mouse.down();
    await page.keyboard.press('Escape');await sleep(950);await page.mouse.up();
    assert.equal(stops.length,0,'Closing the menu cancels an in-flight hold');
    await page.click('#list-tools-trigger');
    await page.mouse.move(point.x,point.y);await page.mouse.down();
    await page.evaluate(()=>fetch('/mock/turn',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({sessionId:'s2'})}));
    await page.waitForFunction(()=>document.getElementById('stop-all-count').textContent==='3');
    await sleep(950);await page.mouse.up();
    assert.equal(stops.length,1,'Hold triggers one request');
    assert.deepEqual(stops[0].sessionIds.sort(),['s1','s3'],'Sessions that started during the hold are excluded');
    await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
    // The completed-turn notice temporarily overlays the search/menu row.
    await page.waitForFunction(()=>!document.getElementById('turn-notice').classList.contains('show'));
    await page.focus('.group-add');await page.keyboard.press('Enter');
    await page.waitForFunction(()=>document.getElementById('compose-sheet').dataset.panelState==='open');
    await page.focus('#compose-close');await page.keyboard.press('Enter');
    await page.waitForFunction(()=>document.getElementById('compose-sheet').hidden);
    assert.equal(await page.$eval('#compose-sheet',el=>el.hidden&&el.getAnimations().length===0),true);
    assert.deepEqual(errors,[]);
    console.log('PASS: 320/390/430 touch bounds, empty recovery, panel reversal/reduced motion, early release and captured global-stop scope.');
  } finally {if(browser)await browser.close();mock.kill();}
})().catch(error=>{console.error(error);process.exitCode=1;});
