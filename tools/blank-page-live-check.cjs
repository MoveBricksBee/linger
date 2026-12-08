'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const puppeteer = require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
(async()=>{
  const browserURL='http://127.0.0.1:'+(process.env.LINGER_DEBUG_PORT||'9335');
  const deadline=Date.now()+45000;
  let browser;
  while(!browser){
    try{browser=await puppeteer.connect({browserURL,defaultViewport:null});}
    catch(error){if(Date.now()>=deadline)throw error;await new Promise(r=>setTimeout(r,500));}
  }
  try {
    let page;
    const mainDeadline=Date.now()+30000;
    while(!page&&Date.now()<mainDeadline){
      page=(await browser.pages()).find(p=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
      if(!page)await new Promise(r=>setTimeout(r,250));
    }
    assert.ok(page,'Linger WebView must be available');
    const errors=[], failed=[], httpErrors=[], logs=[], requests=[];
    page.on('console',m=>logs.push({type:m.type(),text:m.text()}));
    page.on('request',r=>requests.push(r.url()));
    page.on('pageerror',e=>errors.push(e.stack||e.message));
    page.on('requestfailed',r=>failed.push({url:r.url(),error:r.failure()}));
    page.on('response',r=>{if(r.status()>=400||(r.url().includes('/assets/')&&r.headers()['content-type']?.includes('text/html')))httpErrors.push({url:r.url(),status:r.status(),type:r.headers()['content-type']});});
    const snapshot=()=>page.evaluate(()=>({url:location.href,ready:document.readyState,app:document.querySelector('#app')?.innerHTML.slice(0,400),text:document.body.innerText.slice(0,500),tauri:!!window.__TAURI_INTERNALS__,scripts:[...document.scripts].map(s=>s.src)}));
    if(process.argv.includes('--reload'))await page.reload({waitUntil:'domcontentloaded',timeout:20000});
    await page.waitForFunction(()=>document.querySelector('#app')?.innerText.includes('新建会话'),{timeout:30000});
    const nativeLayout=await page.evaluate(async()=>{
      const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});
      return Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3;
    });
    assert.ok(nativeLayout,'WebView viewport must fill the native window');
    await page.screenshot({path:path.resolve(__dirname,'../.linger-recon/blank-page-live.png')});
    const assets=await page.evaluate(async()=>{const out=[];for(const url of ['/','/assets/index-CC4Cx5mt.js?v=busy-until-20261018','/assets/AppShell-BD2qs8dX.js','/assets/style-dvEcO-n1.css']){const r=await fetch(url);out.push({url,status:r.status,length:(await r.text()).length,type:r.headers.get('content-type')});}return out;});
    for(const asset of assets)assert.equal(asset.status,200);
    const runtimeAssets=['monaco-editor-D3yOdVLr.js','setupMonaco-CNV-bOx1.js','editor.main-B7eWfbW1.js','editor.worker-Dpt_xPrs.js','css.worker-DyDu5ynT.js','html.worker-IWNXhnIC.js','json.worker-c4h5s80L.js','ts.worker-BwM5Ha3L.js'];
    const runtime=await page.evaluate(async names=>Promise.all(names.map(async name=>{const r=await fetch('/assets/'+name);return{name,status:r.status,type:r.headers.get('content-type'),length:(await r.text()).length};})),runtimeAssets);
    const sessionRows=await page.$$eval('.linger-ui-sidebar__item[data-session-id]',rows=>rows.length);
    fs.writeFileSync(path.resolve(__dirname,'../.linger-recon/blank-page-live-result.json'),JSON.stringify({errors,failed,httpErrors,logs,runtime,mounted:!!(await snapshot()).app,sessionRows},null,2));
    assert.ok((await snapshot()).app,'Frontend must mount into #app');
    assert.deepEqual(errors,[],'No uncaught frontend errors');
    assert.deepEqual(httpErrors,[],'Assets must not fall back to HTML');
    for(const asset of runtime){assert.equal(asset.status,200);assert.match(asset.type,/javascript/);assert.ok(asset.length>0);}
    console.log('PASS: frontend mounted; all 8 Monaco runtime assets return JavaScript from the executable');
    console.log('Visible session rows: '+sessionRows);
  } finally{browser.disconnect();}
})().catch(e=>{console.error(e);process.exitCode=1;});
