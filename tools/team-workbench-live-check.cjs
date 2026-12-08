// Native Linger verification. Never emulates or resizes the desktop WebView.
// --inspect is read-only; --verify opens/enables the workbench, with no model calls.
// --quit refuses active team execution and visible unsaved forms/composer text.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.resolve(__dirname,'..'),mode=process.argv.find(a=>['--inspect','--verify','--quit'].includes(a))||'--inspect';
const port=process.argv.find(a=>/^\d+$/.test(a))||'9336',hash=value=>crypto.createHash('sha256').update(value).digest('hex');
(async()=>{
 let browser;
 try{
  browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+port,defaultViewport:null,protocolTimeout:15000});
  const page=(await browser.pages()).find(p=>/^http:\/\/tauri\.localhost\/(?:index\.html)?(?:[?#]|$)/.test(p.url()));
  assert.ok(page,'Linger main WebView is available');page.setDefaultTimeout(20000);
  const before=await page.evaluate(async()=>({
   status:await window.__TAURI_INTERNALS__.invoke('dev_team_status'),
   dialogOpen:!!document.getElementById('linger-dev-teams'),
   formOpen:!!document.querySelector('#linger-dev-teams .dt-field'),
   busy:document.querySelector('#linger-dev-teams .dt-panel')?.getAttribute('aria-busy')==='true',
   composerHasText:[...document.querySelectorAll('.linger-ui-composer textarea,.linger-ui-composer [contenteditable=true]')].some(n=>!!(n.value||n.textContent||'').trim())
  }));
  if(mode==='--inspect'){console.log(JSON.stringify({ok:true,...before}));return;}
  if(mode==='--quit'){
   assert.ok(!before.status.executionActive&&!before.busy&&!before.formOpen&&!before.composerHasText,'No active team, visible configuration form or unsent composer text before restart');
   console.log(JSON.stringify({ok:true,restarting:true,before}));
   await page.evaluate(()=>{window.__TAURI_INTERNALS__.invoke('linger_force_exit',{payload:{}}).catch(()=>{});}).catch(()=>{});
   return;
  }
  const assets=['assets/linger-dev-teams.js','assets/linger-dev-teams.css'];
  const served=await page.evaluate(async assets=>Object.fromEntries(await Promise.all(assets.map(async asset=>{const response=await fetch('/'+asset,{cache:'no-store'});if(!response.ok)throw Error(asset+': '+response.status);return[asset,await response.text()];}))),assets);
  const assetChecks=Object.fromEntries(assets.map(asset=>[asset,hash(served[asset])===hash(fs.readFileSync(path.join(root,'frontend',asset)))]));
  assert.ok(Object.values(assetChecks).every(Boolean),'Running desktop serves the updated workbench assets');
  assert.ok(!before.formOpen&&!before.busy,'Do not replace an open configuration form');
  await page.evaluate(()=>window.lingerDevTeams.open());
  await page.waitForFunction(()=>document.querySelector('#linger-dev-teams .dt-panel')?.getAttribute('aria-busy')==='false');
  if(!before.status.configurationEnabled){await page.$$eval('#linger-dev-teams button',buttons=>buttons.find(b=>b.textContent==='启用团队配置').click());}
  await page.waitForFunction(()=>document.querySelector('#linger-dev-teams .dt-panel')?.getAttribute('aria-busy')==='false');
  await page.$$eval('#linger-dev-teams .dt-tabs button',buttons=>buttons.find(b=>b.textContent==='总览').click());
  await page.waitForFunction(()=>document.querySelector('#linger-dev-teams .dt-panel')?.getAttribute('aria-busy')==='false');
  const ui=await page.evaluate(async()=>{
   const native=await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'}),body=document.querySelector('#linger-dev-teams .dt-body');
   return{steps:document.querySelectorAll('.dt-step').length,recovery:!!document.querySelector('.dt-recovery'),error:document.querySelector('.dt-error')?.hidden===false,heading:body.querySelector('h2')?.textContent,bodyFits:body.scrollWidth<=body.clientWidth+1,nativeViewport:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3,viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio}};
  });
  assert.equal(ui.steps,4);assert.ok(!ui.recovery&&!ui.error&&ui.bodyFits&&ui.nativeViewport,'Real configuration loads and the native viewport is preserved');
  const screenshot=path.join(root,'docs/patches/2026-10-27-team-workbench-desktop.png');await page.screenshot({path:screenshot});
  const result={ok:true,assetChecks,ui,screenshot,modelCalls:0};fs.writeFileSync(path.join(root,'docs/patches/2026-10-27-team-workbench-live.json'),JSON.stringify(result,null,2));console.log(JSON.stringify(result));
 }finally{browser?.disconnect();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
