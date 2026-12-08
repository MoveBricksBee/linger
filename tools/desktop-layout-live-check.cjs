// Native WebView checks must preserve its real viewport; --repair removes a
// metrics override through native recovery. No chat requests are sent.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
(async()=>{
 const port=process.argv.find(a=>/^\d+$/.test(a))||'9465';
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+port,defaultViewport:null});
 try{
  const page=(await browser.pages()).find(p=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
  assert.ok(page,'Main Linger WebView');
  await page.waitForSelector('.linger-env-status__btn',{timeout:30000});
  if(process.argv.includes('--environment'))await page.waitForSelector('.linger-env-status__btn.rules-ok',{timeout:30000});
  if(process.argv.includes('--no-history-button'))await page.waitForSelector('.linger-ui-toolbar-btn .bx-pulse',{timeout:30000});
  const metrics=()=>page.evaluate(async()=>{
   const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});
   const scale=await __TAURI_INTERNALS__.invoke('plugin:window|scale_factor',{label:'linger-authorized-main'});
   const root=document.querySelector('#app').getBoundingClientRect(),archive=document.querySelector('[data-mirror-archive]');
   const environment=document.querySelector('.linger-env-status__btn');
   return {width:innerWidth,height:innerHeight,dpr:devicePixelRatio,native,scale,guard:window.lingerViewportGuard?.version,root:{width:root.width,height:root.height},environment:environment?{text:environment.textContent,ready:environment.classList.contains('rules-ok'),rows:[...document.querySelectorAll('.linger-env-status__menu button')].map(n=>n.textContent)}:null,archive:archive?{text:archive.textContent,label:archive.getAttribute('aria-label'),width:archive.getBoundingClientRect().width,height:archive.getBoundingClientRect().height,icon:!!archive.querySelector('.bx-history')}:null};
  });
  const before=await metrics();
  if(process.argv.includes('--repair')){
   await page.evaluate(({width,height,dpr})=>__TAURI_INTERNALS__.invoke('repair_main_viewport',{width,height,dpr}),before);
   await page.waitForFunction(async()=>{
    const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});
    return Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3;
   },{timeout:10000});
  }
  const after=await metrics();
  console.log(JSON.stringify({before,after},null,2));
  assert.ok(Math.abs(after.width*after.dpr-after.native.width)<=3,'Viewport fills native window width');
  assert.ok(Math.abs(after.height*after.dpr-after.native.height)<=3,'Viewport fills native window height');
  assert.equal(after.root.width,after.width);assert.equal(after.root.height,after.height);
  if(process.argv.includes('--no-history-button'))assert.equal(after.archive,null,'Separate history button is removed');
  if(process.argv.includes('--environment')){assert.equal(after.environment?.ready,true);assert.deepEqual(after.environment.rows,['BridgeBridge 已连接']);}
  fs.mkdirSync(path.resolve(__dirname,'../.linger-recon'),{recursive:true});
  await page.screenshot({path:path.resolve(__dirname,'../.linger-recon/desktop-layout-live.png')});
 }finally{browser.disconnect();}
})().catch(error=>{console.error(error);process.exitCode=1;});
