// Read-only migration/UI/download checks for the existing colorful Logo reply.
// No prompts are submitted; native desktop viewports are never overridden.
'use strict';
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const assert = require('node:assert/strict');
const puppeteer = require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.join(__dirname,'..'), home = path.join(process.env.APPDATA,'com.linger.app');
const settings = JSON.parse(fs.readFileSync(path.join(home,'settings.json'),'utf8'));
const token = settings.mobileSyncToken, origin = 'http://127.0.0.1:'+settings.mobileSyncPort;
const sessionId = 'chatgpt-01a16b76-9969-7e00-83e9-bb9af6c961a5';
const hash = bytes => crypto.createHash('sha256').update(bytes).digest('hex');
(async()=>{
  const sessions = JSON.parse(fs.readFileSync(path.join(home,'sessions.json'),'utf8')).sessions;
  const session = sessions.find(s=>s.id===sessionId); assert.ok(session);
  const message = session.messages.find(m=>m.id==='m1792811677487-2'); assert.ok(message);
  const refs = [...message.body.matchAll(/\/__linger_artifacts\/([a-f0-9]{64})\/([^\s)]+)/g)];
  assert.equal(refs.length,2,'Existing PNG and prompt links were restored');
  const png = refs.find(r=>decodeURIComponent(r[2]).endsWith('.png'));
  assert.ok(png);
  const beforePath = path.join(root,'.linger-recon/artifacts-sessions-before.json');
  if(fs.existsSync(beforePath)) {
    const old=JSON.parse(fs.readFileSync(beforePath,'utf8')).sessions.find(s=>s.id===sessionId).messages.find(m=>m.id===message.id);
    assert.deepEqual({...message,body:''},{...old,body:''},'Migration preserves all message metadata');
  }
  const get = id => fetch(origin+'/api/artifacts/'+id+'?k='+encodeURIComponent(token));
  const response=await get(png[1]); assert.equal(response.status,200); const file=await response.json();
  const original=fs.readFileSync('C:/lcc/workspace/hellome/skills_src/dist/social-auto-upload-logo-v2-colorful.png');
  assert.equal(hash(Buffer.from(file.data,'base64')),hash(original),'Cached PNG keeps all original bytes');
  assert.equal((await fetch(origin+'/api/artifacts/'+png[1])).status,401);
  assert.equal((await get('../bad')).status,404);
  const browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  let desktop,pc,previousSession,previousFilter;
  const screenshots=[];
  try {
    const phone=await browser.newPage(); await phone.setViewport({width:390,height:844,isMobile:true});
    await phone.evaluateOnNewDocument(()=>localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt'));
    await phone.goto(origin+'/#k='+encodeURIComponent(token),{waitUntil:'domcontentloaded'});
    await phone.waitForSelector('.session-item[data-session-id="'+sessionId+'"]');
    await phone.$eval('.session-item[data-session-id="'+sessionId+'"]',row=>row.click());
    desktop=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
    pc=(await desktop.pages()).find(p=>/^(?:https?:\/\/tauri\.localhost|tauri:\/\/localhost)\/(?:index\.html)?$/.test(p.url())); assert.ok(pc);
    previousSession=await pc.evaluate(async()=>(await window.__TAURI_INTERNALS__.invoke('get_state')).activeSessionId);
    previousFilter=await pc.$eval('.linger-ui-sidebar__status-chip--on',b=>b.textContent.replace(/\d+/g,''));
    await pc.$$eval('.linger-ui-sidebar__status-chip',bs=>bs.find(b=>b.textContent.startsWith('全部')).click());
    await pc.waitForSelector('[data-session-id="'+sessionId+'"]'); await pc.$eval('[data-session-id="'+sessionId+'"]',n=>n.click());
    for(const [name,page] of [['pc',pc],['phone',phone]]) {
      const selector='a.linger-artifact-link[href*="'+png[1]+'"]';
      await page.waitForSelector(selector); await page.$eval(selector,n=>n.scrollIntoView({block:'center'}));
      await page.waitForFunction(selector=>[...document.querySelectorAll(selector+' img')].some(img=>img.naturalWidth>0),{},selector);
      await page.$eval(selector,n=>n.click());
      await page.waitForFunction(()=>document.querySelector('.linger-artifact-full-image')?.naturalWidth>0);
      const pixels=await page.$eval('.linger-artifact-full-image',img=>[img.naturalWidth,img.naturalHeight]);
      const screenshot=path.join(root,'.linger-recon/artifacts-live-'+name+'.png'); await page.screenshot({path:screenshot}); screenshots.push({name,pixels,path:screenshot});
      await page.keyboard.press('Escape');
    }
    const downloads=path.join(root,'.linger-recon/artifacts-download-check'); fs.mkdirSync(downloads,{recursive:true});
    const cdp=await phone.createCDPSession(); await cdp.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:downloads});
    await phone.$eval('a.linger-artifact-link[href*="'+png[1]+'"]',n=>n.click());
    await phone.waitForFunction(()=>document.querySelector('dialog button')?.disabled===false);
    const target=path.join(downloads,file.name); if(fs.existsSync(target)) fs.unlinkSync(target);
    const downloaded=new Promise((resolve,reject)=>{const watcher=fs.watch(downloads,()=>{if(fs.existsSync(target)){watcher.close();clearTimeout(timer);resolve();}});const timer=setTimeout(()=>{watcher.close();reject(Error('Download did not complete'));},15000);});
    await phone.$eval('dialog button',b=>b.click()); await downloaded;
    assert.equal(hash(fs.readFileSync(target)),hash(original)); await phone.keyboard.press('Escape');
    const result={ok:true,sessionId,messageId:message.id,restoredFiles:refs.length,originalBytesPreserved:true,downloadVerified:true,unauthorizedRejected:true,screenshots};
    fs.writeFileSync(path.join(root,'.linger-recon/artifacts-live-result.json'),JSON.stringify(result,null,2)); console.log(JSON.stringify(result));
  } finally {
    if(pc&&previousSession) await pc.$eval('[data-session-id="'+previousSession+'"]',n=>n.click()).catch(()=>{});
    if(pc&&previousFilter) await pc.$$eval('.linger-ui-sidebar__status-chip',(bs,text)=>bs.find(b=>b.textContent.replace(/\d+/g,'')===text)?.click(),previousFilter).catch(()=>{});
    if(desktop) desktop.disconnect(); await browser.close();
  }
})().catch(error=>{console.error(String(error.message).replaceAll(token,'<redacted>'));process.exitCode=1;});
