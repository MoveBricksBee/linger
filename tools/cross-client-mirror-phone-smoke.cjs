'use strict';
// Real mobile bundle, isolated HTTP/SSE fixtures, legacy MCP IDs for each supported source.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const source=fs.readFileSync(path.join(__dirname,'owned-clients-smoke.cjs'),'utf8');
const prefix=source.slice(0,source.indexOf('(async()=>'));
(async()=>{
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{for(const engine of ['grok','chatgpt','claude','kiro','antigravity']){
  const setup=prefix.replace("let engine='kiro';",'let engine='+JSON.stringify(engine)+';')
   .replace('const sessions={kiro:[],antigravity:[]};','const sessions={grok:[],chatgpt:[],claude:[],kiro:[],antigravity:[]};')
   .replace(/\be\+'-existing'/g,"'mcp-123-1'");
  const {server,streams,calls}=new Function('require','__dirname',setup+'\nreturn {server,streams,calls};')(require,__dirname);
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));page.setDefaultTimeout(15000);
  try{
   await page.setViewport({width:390,height:844,isMobile:true});
   await page.evaluateOnNewDocument(e=>{
    const scope=JSON.stringify([location.origin,'fixture-user','owned-fixture']);
    localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1',e);
   },engine);
   await page.goto('http://127.0.0.1:'+server.address().port+'/#k=fixture',{waitUntil:'domcontentloaded'});
   await page.waitForSelector('.session-item[data-session-id="mcp-123-1"]').catch(async error=>{
    console.error({engine,errors,routes:calls.map(c=>c.route),diagnostic:await page.evaluate(()=>({text:document.body.textContent.replace(/\s+/g,' ').slice(0,1800),rows:Array.from(document.querySelectorAll('[data-session-id]')).map(n=>n.dataset.sessionId)}))});throw error;
   });
   await page.$eval('.session-item[data-session-id="mcp-123-1"]',n=>n.click());
   await page.waitForSelector('#chat-screen:not([hidden])');
   assert.equal(await page.$('#mirror-btn, #mirror-sheet'),null);
   await page.waitForFunction(()=>{const head=document.querySelector('#turn-live .turn-live-head');if(head?.getAttribute('aria-expanded')==='false')head.click();return document.getElementById('turn-live').textContent.includes('owned fixture execution');});
   assert.ok(calls.some(c=>c.route==='/api/mirror/subscribe'&&c.body.composerId==='mcp-123-1'));
   assert.deepEqual(errors,[]);
   console.log(engine+' phone MCP project row and execution mirror passed');
  }finally{await page.close();for(const stream of streams)stream.end();await new Promise(resolve=>server.close(resolve));}
 }}finally{await browser.close();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
