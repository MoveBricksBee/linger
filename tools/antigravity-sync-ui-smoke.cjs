'use strict';
// Render the shipped UI in a separate browser; do not connect to a native WebView.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
const engine=process.env.MIRROR_TEST_ENGINE||'antigravity';
const setup=fixture.slice(0,fixture.indexOf('(async () =>'))
 .replaceAll('chatgpt-scroll','mcp-123-1').replaceAll("'chatgpt'",JSON.stringify(engine));
const {server}=new Function('require','__dirname',setup+'\nreturn {server};')(require,__dirname);
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewport({width:1280,height:820});
  await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
  await page.waitForSelector('.linger-ui-sidebar__group-head[data-group-key="c:/projects/scroll"]');
  await page.waitForSelector('.linger-ui-mirror-live');
  const result=await page.evaluate(()=>({
   engine:localStorage.getItem('linger:client-engine'),
   groups:Array.from(document.querySelectorAll('.linger-ui-sidebar__group-head'),el=>el.dataset.groupKey),
   subscribed:window.__calls.filter(([cmd])=>cmd==='mirror_subscribe').map(([,args])=>args),
   mirrorVisible:!!document.querySelector('.linger-ui-mirror-live')?.getBoundingClientRect().height
  }));
  assert.equal(result.engine,engine);
  assert.ok(result.subscribed.some(args=>args.payload?.composerId==='mcp-123-1'||args.composerId==='mcp-123-1'));
  assert.equal(result.mirrorVisible,true);assert.deepEqual(errors,[]);
  const out=path.join(__dirname,'../.linger-recon/antigravity-sync-check');fs.mkdirSync(out,{recursive:true});
  await page.screenshot({path:path.join(out,engine+'-desktop-fixture.png')});
  fs.writeFileSync(path.join(out,engine+'-desktop-fixture.json'),JSON.stringify({ok:true,...result},null,2)+'\n');
  console.log(JSON.stringify({ok:true,...result}));
 }finally{await browser.close();await new Promise(resolve=>server.close(resolve));}
})().catch(error=>{console.error(error.stack);process.exitCode=1;server.close();});
