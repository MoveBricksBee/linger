// Read-only verification of the running native build; no conversation mutations.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path');
const {mainPage} = require('./desktop-cdp.cjs');
(async()=>{
 const page = await mainPage();
 try {
  const state = await page.evaluate(`(async()=>{
   const source=await(await fetch('/assets/AppShell-BD2qs8dX.js')).text();
   const native=await __TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});
   const pinia=document.querySelector('#app').__vue_app__?.config.globalProperties.$pinia;
   const store=[...(pinia?._s?.values()||[])].find(value=>Array.isArray(value.sessions));
   return {version:await __TAURI_INTERNALS__.invoke('plugin:app|version'),
    sessions:store?.sessions.length,
    mainReady:!!document.querySelector('.linger-ui-main'),
    removedPrompt:!source.includes('MCP 工作流协议未部署')&&!source.includes('__name: "NoRules"'),
    retryAvailable:source.includes('续聊配置待重试')&&source.includes('deploymentError'),
    oldPromptVisible:document.body.textContent.includes('MCP 工作流协议未部署'),
    viewportFits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3};
  })()`);
  assert.ok(state.mainReady,'Chat must be ready');
  assert.ok(state.removedPrompt,'Running bundle must contain the removal');
  assert.ok(state.retryAvailable,'Running bundle must retain retry details');
  assert.equal(state.oldPromptVisible,false);
  assert.ok(state.viewportFits,'Native viewport must fit the window');
  const out=path.resolve(__dirname,'../.linger-recon');fs.mkdirSync(out,{recursive:true});
  const before=path.join(out,'rules-autoconfig-before-restart.json');
  if(fs.existsSync(before))assert.equal(state.sessions,JSON.parse(fs.readFileSync(before,'utf8')).sessions,'Sessions must survive restart');
  const capture=await page.call('Page.captureScreenshot',{format:'png'});
  fs.writeFileSync(path.join(out,'rules-autoconfig-live.png'),Buffer.from(capture.data,'base64'));
  fs.writeFileSync(path.join(out,'rules-autoconfig-live.json'),JSON.stringify(state,null,2));
  console.log(JSON.stringify({ok:true,...state}));
 } finally { page.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});
