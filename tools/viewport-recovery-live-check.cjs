// Fault injection against Linger's real main WebView. Sends no chat messages.
// Requires a build with viewport recovery; restores emulation/window state on failure.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const port=process.argv.find(a=>/^\d+$/.test(a))||'9336';
const options={browserURL:'http://127.0.0.1:'+port,defaultViewport:null};
const output=path.resolve(__dirname,'../.linger-recon');
const label='linger-authorized-main';
const metrics=page=>page.evaluate(async label=>{
  const invoke=window.__TAURI_INTERNALS__.invoke;
  const native=await invoke('plugin:window|inner_size',{label});
  const root=document.querySelector('#app').getBoundingClientRect();
  return {width:innerWidth,height:innerHeight,dpr:devicePixelRatio,native,
    root:{width:root.width,height:root.height},maximized:await invoke('plugin:window|is_maximized',{label}),
    guard:window.lingerViewportGuard?.version,
    fits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3};
},label);
const settled=page=>page.waitForFunction(async label=>{
  const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label});
  return Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3;
},{timeout:15000,polling:100},label);
const main=async browser=>{
  const page=(await browser.pages()).find(p=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
  assert.ok(page,'Native Linger main WebView is available');return page;
};
(async()=>{
  let browser=await puppeteer.connect(options),page=await main(browser),cdp;
  const before=await metrics(page),results=[];
  assert.equal(before.guard,1,'Install the build with native recovery before fault injection');
  const toggle=()=>page.evaluate(label=>__TAURI_INTERNALS__.invoke('plugin:window|internal_toggle_maximize',{label}),label);
  try{
    await settled(page);cdp=await page.createCDPSession();
    for(const deviceScaleFactor of [0,1]){
      await cdp.send('Emulation.setDeviceMetricsOverride',{width:800,height:600,deviceScaleFactor,mobile:false});
      const fault=await metrics(page);assert.equal(fault.width,800,'Reproduce the original shrunken viewport');
      await settled(page);const recovered=await metrics(page);assert.equal(recovered.fits,true);
      results.push({test:'auto-recover-connected',deviceScaleFactor,fault,recovered});
    }
    await cdp.send('Emulation.setDeviceMetricsOverride',{width:800,height:600,deviceScaleFactor:1,mobile:false});
    await cdp.detach();cdp=null;browser.disconnect();
    browser=await puppeteer.connect(options);page=await main(browser);
    await settled(page);results.push({test:'recover-after-disconnect',...(await metrics(page))});
    await toggle();await page.waitForFunction(async({label,was})=>
      (await __TAURI_INTERNALS__.invoke('plugin:window|is_maximized',{label}))!==was,
      {timeout:5000},{label,was:before.maximized});
    await settled(page);results.push({test:'native-resize',...(await metrics(page))});
    fs.mkdirSync(output,{recursive:true});
    await page.screenshot({path:path.join(output,'viewport-recovery-resized.png')});
    await toggle();await settled(page);
    results.push({test:'restore-native-size',...(await metrics(page))});
    assert.equal((await metrics(page)).maximized,before.maximized);
    await page.reload({waitUntil:'domcontentloaded'});
    await page.waitForFunction(()=>window.lingerViewportGuard?.version===1);
    await page.waitForSelector('.linger-ui-sidebar');await settled(page);
    results.push({test:'reload-keeps-guard',...(await metrics(page))});
    await page.screenshot({path:path.join(output,'viewport-recovery-final.png')});
    fs.writeFileSync(path.join(output,'viewport-recovery-result.json'),JSON.stringify({ok:true,before,results,promptsSent:0},null,2));
    console.log(JSON.stringify({ok:true,tests:results.map(r=>r.test),final:await metrics(page),promptsSent:0}));
  }finally{
    if(browser.connected){
      const cleanup=cdp||await page.createCDPSession();
      await cleanup.send('Emulation.clearDeviceMetricsOverride').catch(()=>{});
      if((await metrics(page)).maximized!==before.maximized)await toggle();
      await settled(page).catch(()=>{});await cleanup.detach().catch(()=>{});browser.disconnect();
    }
  }
})().catch(error=>{console.error(error);process.exitCode=1;});
