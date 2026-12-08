// Isolated browser regression: native image paths and multiple completed image outputs.
'use strict';
const assert = require('node:assert/strict'), fs = require('node:fs'), path = require('node:path');
const cp = require('node:child_process'), spawn = cp.spawn;
cp.spawn = (command, args, options) => spawn(command, args, {...options, windowsHide:true});
require('node:module').syncBuiltinESMExports();
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const root = path.resolve(__dirname, '..');
const shell = fs.readFileSync(path.join(root,'frontend/assets/AppShell-BD2qs8dX.js'),'utf8');
const revealSource = shell.slice(shell.indexOf('function lingerMirrorRevealStep('),shell.indexOf('var lingerMirrorTermBins ='));
const reveal = new Function('lingerMirrorRevealTick','lingerMirrorReveal','lingerMirrorRevealNext',revealSource+'\nreturn lingerMirrorRevealStep;')(
  {value:0},{id:'',shown:'',target:'',raf:0},(_,text)=>text.slice(0,1));
for(let frame=0;frame<10;frame++)for(const id of ['one','two']){
  const step={bubbleId:'codex-output-'+id,kind:'text',live:true,detail:'[截图](/__linger_artifacts/id/image.png)'};
  assert.equal(reveal(step),step,'Completed image links must never enter the shared typewriter');
}
const fixture = fs.readFileSync(path.join(__dirname, 'chatgpt-scroll-smoke.cjs'), 'utf8');
const {server} = new Function('require', '__dirname', fixture.slice(0, fixture.indexOf('(async () =>'))+'\nreturn {server};')(require, __dirname);
let browser;
(async()=>{
  await new Promise(resolve=>server.listen(0, '127.0.0.1', resolve));
  browser = await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
  const page = await browser.newPage(), errors = [];
  page.on('pageerror', error=>errors.push(error.message));
  await page.setViewport({width:1280,height:1100});
  await page.goto('http://127.0.0.1:'+server.address().port, {waitUntil:'networkidle2'});
  await page.waitForSelector('.linger-ui-mirror-live');
  const data = fs.readFileSync(path.join(root,'frontend/assets/linger-icon.png')).toString('base64');
  await page.evaluate(data=>{
    const id = 'a'.repeat(64), name = '截图 (1).png', fullPath = 'C:/audit/'+name;
    const link = '[截图](/__linger_artifacts/'+id+'/'+encodeURIComponent(name)+')';
    const stamp = new Date().toISOString();
    const image = {bubbleId:'codex-item-image',kind:'tool',label:'view_image',status:'completed',revision:'v1',createdAt:stamp,
      detail:'file:///C:/audit/%E6%88%AA%E5%9B%BE%20(1).png',facet:{type:'chatgpt',activity:'tool',view:'image',path:'file:///C:/audit/%E6%88%AA%E5%9B%BE%20(1).png',fullPath},expandable:true};
    // Also accept already-cached records from older backends with live:true.
    const steps = [image,...['one','two'].map(key=>({bubbleId:'codex-output-'+key,kind:'text',label:'回复',revision:'v1',createdAt:stamp,
      detail:link,live:true,facet:{type:'chatgpt',activity:'text'}}))];
    const invoke = window.__TAURI_INTERNALS__.invoke;
    window.imageRequests = [];window.nativeImageReads = 0;
    window.__TAURI_INTERNALS__.invoke = async(cmd, payload)=>{
      if(cmd==='read_artifact')return {name,mime:'image/png',data,size:atob(data).length};
      if(cmd==='mirror_archive'){
        if(payload.kind==='native'){window.nativeImageReads++;return {cursor:window.__mirror.seq,totalSteps:steps.length,steps,removed:[]};}
        if(payload.kind==='preview'){
          window.imageRequests.push(payload);
          if(payload.bubbleId!==image.bubbleId||payload.path!==fullPath)throw Error('Image path differs from its bound record');
          return {id,name};
        }
        if(payload.kind==='body'){
          const text = payload.bubbleId===image.bubbleId?image.detail:link;
          return {text,nextOffset:Array.from(text).length,totalChars:Array.from(text).length,done:true,revision:'v1',
            ...(payload.bubbleId===image.bubbleId?{presentation:{inputChars:0,outputStart:Array.from(text).length,view:'image',path:fullPath}}:{})};
        }
      }
      return invoke(cmd,payload);
    };
    window.__mirror.steps=steps;window.__mirror.order=steps.map(row=>row.bubbleId);window.__mirror.totalSteps=steps.length;window.__emitMirror();
  }, data);
  const mirror = '.linger-ui-mirror-live--chatgpt';
  await page.waitForSelector(mirror+' .linger-ui-chatgpt-activity__head');
  await page.$eval(mirror+' .linger-ui-chatgpt-activity__head', node=>node.click());
  await page.waitForFunction(selector=>{
    const host=document.querySelector(selector), images=host?.querySelectorAll('.linger-artifact-thumb');
    return images?.length===2 && [...images].every(img=>img.naturalWidth>0) && host.querySelector('.linger-format-image')?.naturalWidth>0;
  },{},mirror);
  for(let pass=0;pass<4;pass++){
    await page.evaluate(()=>window.__emitMirror());
    await page.waitForFunction(selector=>{
      const host=document.querySelector(selector);
      return host.querySelectorAll('.linger-artifact-thumb').length===2 && ![...host.querySelectorAll('p')].some(node=>node.textContent.trim()==='[');
    },{},mirror);
  }
  await page.$eval(mirror+' .linger-format-file-open', node=>node.click());
  await page.waitForFunction(()=>document.querySelector('.linger-artifact-full-image')?.naturalWidth>0);
  await page.$eval('.linger-artifact-close', node=>node.click());
  const requests=await page.evaluate(()=>window.imageRequests);
  await page.waitForFunction(()=>window.nativeImageReads>0);
  assert.ok(requests.length>0);
  assert.ok(requests.every(row=>row.path==='C:/audit/截图 (1).png'));
  assert.deepEqual(errors,[]);
  const output=path.join(root,'.linger-recon/mirror-image-uri');fs.mkdirSync(output,{recursive:true});
  await page.screenshot({path:path.join(output,'desktop.png'),fullPage:true});
  console.log('PASS: native file-URL image card, inline thumbnail, authorized full preview, two output images across repeated mirror updates, no stray brackets or page errors.');
})().catch(error=>{console.error(error.stack);process.exitCode=1;}).finally(async()=>{
  if(browser)await browser.close();server.closeAllConnections();await new Promise(resolve=>server.close(resolve));
});
