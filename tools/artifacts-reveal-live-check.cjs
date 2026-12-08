// Real desktop reveal IPC and Explorer selection; no chat messages are changed.
'use strict';
const fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto'),assert=require('node:assert/strict');
const {spawnSync}=require('node:child_process');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const root=path.join(__dirname,'..'),home=path.join(process.env.APPDATA,'com.linger.app');
const settings=JSON.parse(fs.readFileSync(path.join(home,'settings.json'),'utf8'));
const origin='http://127.0.0.1:'+settings.mobileSyncPort;
const cache=path.join(home,'artifacts'),evidence=path.join(root,'.linger-recon');
const bytes=Buffer.from('# 文件所在位置\n\n目录定位实机验证。\n');
function fixture(name,original) {
  const id=crypto.createHash('sha256').update(name).update(Buffer.from([0])).update(bytes).digest('hex');
  fs.mkdirSync(cache,{recursive:true});
  fs.writeFileSync(path.join(cache,id),bytes);
  fs.writeFileSync(path.join(cache,id+'.json'),JSON.stringify({name,mime:'text/markdown',size:bytes.length}));
  let target=path.join(cache,'opened',id,'产物-'+name);
  if(original) {
    target=path.join(evidence,name);fs.writeFileSync(target,bytes);
    fs.writeFileSync(path.join(cache,id+'.source.json'),JSON.stringify(target));
  }
  return {id,name,target,original};
}
async function selected(target) {
  const literal="'"+target.replaceAll("'","''")+"'";
  const script='$target='+literal+'; $found=$false; $shell=New-Object -ComObject Shell.Application; foreach($window in $shell.Windows()){try{foreach($item in $window.Document.SelectedItems()){if($item.Path -eq $target){$found=$true}}}catch{}}; Write-Output $found';
  for(let attempt=0;attempt<20;attempt++) {
    const result=spawnSync('powershell.exe',['-NoProfile','-Command',script],{encoding:'utf8',windowsHide:true});
    if(result.status===0 && result.stdout.trim()==='True') return true;
    await new Promise(resolve=>setTimeout(resolve,150));
  }
  return false;
}
(async()=>{
  const fixtures=[fixture('源文件定位 (测试).md',true),fixture('缓存文件定位.md',false)];
  const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
  let pc;const results=[];
  try {
    pc=(await browser.pages()).find(p=>/^https?:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url()));assert.ok(pc);
    const shipped=await pc.evaluate(async()=>(await fetch('/assets/linger-artifacts.js')).text());
    assert.equal(shipped,fs.readFileSync(path.join(root,'frontend/assets/linger-artifacts.js'),'utf8'));
    assert.equal(await (await fetch(origin+'/artifacts.js')).text(),shipped);
    await pc.evaluate(()=>{
      window.__revealProbe={focus:document.activeElement};
    });
    for(const ref of fixtures) {
      await pc.evaluate(async ref=>{
        await window.lingerArtifacts.preview(ref);
        [...document.querySelectorAll('dialog.linger-artifact-dialog')].at(-1).dataset.revealProbe='1';
      },ref);
      const dialog='dialog[data-reveal-probe="1"]';
      await pc.waitForSelector(dialog+' h1');
      const labels=await pc.$$eval(dialog+' .linger-artifact-head button',ns=>ns.map(n=>n.textContent));
      assert.deepEqual(labels,['用默认程序打开','打开文件所在位置','关闭']);
      const screenshot=path.join(evidence,'artifacts-reveal-'+(ref.original?'original':'cache')+'.png');
      await pc.screenshot({path:screenshot});
      const button=await pc.evaluateHandle(selector=>[...document.querySelectorAll(selector+' button')].find(n=>n.textContent==='打开文件所在位置'),dialog);
      try {await button.asElement().click();}finally{await button.dispose();}
      await pc.waitForFunction(()=>[...document.querySelectorAll('dialog[data-reveal-probe="1"] button')].some(n=>n.textContent==='打开文件所在位置'&&!n.disabled));
      assert.equal(await pc.$eval(dialog,n=>n.querySelector('.linger-artifact-error')?.textContent||''),'','Native reveal succeeds');
      assert.deepEqual(fs.readFileSync(ref.target),bytes);
      assert.equal(await selected(ref.target),true,'Explorer selects '+ref.name);
      await pc.evaluate(selector=>document.querySelector(selector)?.close(),dialog);
      results.push({original:ref.original,id:ref.id,target:ref.target,explorerSelected:true,screenshot});
    }
    const rejected=await pc.evaluate(async()=>{
      try {await window.__TAURI_INTERNALS__.invoke('reveal_artifact',{id:'../sessions.json'});return false;}catch{return true;}
    });assert.equal(rejected,true);
    const result={ok:true,shippedViewerMatches:true,invalidIdRejected:true,results};
    fs.writeFileSync(path.join(evidence,'artifacts-reveal-live-result.json'),JSON.stringify(result,null,2));
    console.log(JSON.stringify(result));
  } finally {
    if(pc)await pc.evaluate(()=>{
      document.querySelectorAll('dialog[data-reveal-probe="1"]').forEach(n=>n.close());
      if(window.__revealProbe){window.__revealProbe.focus?.focus();delete window.__revealProbe;}
    }).catch(()=>{});
    browser.disconnect();
  }
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
