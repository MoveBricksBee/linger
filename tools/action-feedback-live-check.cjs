// Read-only check of the intended native backend. Never emulates its viewport.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const port=Number(process.argv[2]||9336),bridgePort=Number(process.argv[3]);
assert.ok(Number.isInteger(bridgePort)&&bridgePort>0,'Pass the intended get_state.bridgePort');
const out=path.resolve(process.argv[4]||path.join(__dirname,'../output/action-feedback-20261115/native.json'));
const manifest=process.argv[5]?JSON.parse(fs.readFileSync(path.resolve(process.argv[5]),'utf8')):null;
const hash=value=>crypto.createHash('sha256').update(value).digest('hex');
(async()=>{
  let browser,page;const deadline=Date.now()+30000;
  try{
    while(!browser&&Date.now()<deadline){try{browser=await puppeteer.connect({browserURL:'http://127.0.0.1:'+port,defaultViewport:null,protocolTimeout:7000});}catch{await new Promise(resolve=>setTimeout(resolve,300));}}
    assert.ok(browser,'Native debugger is ready');
    while(!page&&Date.now()<deadline){
      for(const candidate of await browser.pages()){
        if(!/^http:\/\/tauri\.localhost\/(?:index\.html)?(?:[?#]|$)/.test(candidate.url()))continue;
        try{if(await candidate.evaluate(async expected=>(await window.__TAURI_INTERNALS__.invoke('get_state')).bridgePort===expected,bridgePort)){page=candidate;break;}}catch{/* Startup/auth pages may not be ready. */}
      }
      if(!page)await new Promise(resolve=>setTimeout(resolve,250));
    }
    assert.ok(page,'Selected the intended backend by bridgePort');
    await page.waitForSelector('.linger-ui-sidebar');
    const assets=['index.html','assets/linger-interactions.js','assets/linger-interactions.css','assets/linger-tooltip.js','assets/linger-format.js','assets/linger-autonomous.js','assets/linger-account.js','assets/linger-dev-teams.js','assets/linger-session-autonomy.js','assets/linger-instructions.js','assets/AppShell-BD2qs8dX.js','assets/useChatManager-q6NxuCFM.js'];
    const served=await page.evaluate(async assets=>Object.fromEntries(await Promise.all(assets.map(async asset=>{
      const response=await fetch('/'+asset,{cache:'no-store'});if(!response.ok)throw Error(asset+': '+response.status);return[asset,await response.text()];
    }))),assets);
    const assetChecks=Object.fromEntries(assets.map(asset=>[asset,hash(served[asset])===(manifest?.inputs[path.join('frontend',asset)]||hash(fs.readFileSync(path.resolve(__dirname,'../frontend',asset))))]));
    assert.ok(Object.values(assetChecks).every(Boolean),'Running desktop assets match the verified frontend');
    const ui=await page.evaluate(async()=>{
      const native=await window.__TAURI_INTERNALS__.invoke('plugin:window|inner_size',{label:'linger-authorized-main'});
      return{viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio},native,
        apiReady:['feedback','notify','announce','send'].every(name=>typeof window.lingerInteractions?.[name]==='function'),
        tooltipReady:!!window.__lingerTooltipInstalled,
        nativeViewport:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3};
    });
    assert.ok(ui.apiReady&&ui.tooltipReady&&ui.nativeViewport,'Feedback installed; native viewport preserved');
    fs.mkdirSync(path.dirname(out),{recursive:true});
    const result={ok:true,bridgePort,assetChecks,ui,sourceSnapshot:manifest?.startedAt||null,readOnly:true,promptsSent:0};
    fs.writeFileSync(out,JSON.stringify(result,null,2));fs.writeFileSync(path.join(path.dirname(out),'native-desktop.png'),await page.screenshot());
    console.log(JSON.stringify(result));
  }finally{browser?.disconnect();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
