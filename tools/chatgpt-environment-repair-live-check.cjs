// Read-only verification of the installed Linger build. Never restarts ChatGPT.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),os=require('node:os');
const puppeteer=require(path.join(os.tmpdir(),'linger-mobile-probe/node_modules/puppeteer-core'));
(async()=>{
  const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+(process.argv[2]||'9336'),defaultViewport:null});
  try {
    const page=(await browser.pages()).find(p=>/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));
    assert.ok(page,'Running native Linger window');
    const result=await page.evaluate(async()=>{
      const source=await (await fetch('/assets/linger-chatgpt-environment.js')).text();
      const status=await window.__TAURI_INTERNALS__.invoke('linger_chatgpt_environment_status');
      return {persistentFailureFeedback:source.includes('修复未完成，点击重试'),
        explicitRestartWarning:source.includes('正常退出失败时将结束其主进程后重启'),
        status,viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio}};
    });
    assert.equal(result.persistentFailureFeedback,true,'New failure feedback is installed');
    assert.equal(result.explicitRestartWarning,true,'New confirmation warning is installed');
    assert.equal(typeof result.status.connected,'boolean','Real backend status command responds');
    const dir=path.resolve(__dirname,'../.linger-recon/chatgpt-environment-repair');
    fs.mkdirSync(dir,{recursive:true});
    await page.screenshot({path:path.join(dir,'native-installed.png')});
    fs.writeFileSync(path.join(dir,'native-status.json'),JSON.stringify(result,null,2));
    console.log(JSON.stringify({ok:true,...result,promptsSent:0,restartsRequested:0}));
  } finally {browser.disconnect();}
})().catch(error=>{console.error(error);process.exitCode=1;});
