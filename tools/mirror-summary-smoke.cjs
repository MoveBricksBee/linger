// Render the shipped app with two simultaneous published summary rows.
'use strict';
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture=fs.readFileSync(path.join(__dirname,'chatgpt-scroll-smoke.cjs'),'utf8');
const {server}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async () =>'))+'\nreturn {server};')(require,__dirname);
const summaries=[('公开摘要第一段，完整显示所有行。\n').repeat(12)+'末尾甲🦅',('另一个公开摘要，不能重置第一段。\n').repeat(10)+'末尾乙🦅'];
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setViewport({width:1280,height:900});
  await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
  await page.waitForSelector('.linger-ui-mirror-live');
  for(let pass=0;pass<5;pass++){
   await page.evaluate(summaries=>{
    const stamp=new Date().toISOString();
    window.__mirror.order=['summary-a','tool','summary-b'];window.__mirror.totalSteps=3;
    window.__mirror.steps=[
     {bubbleId:'summary-a',kind:'think',label:'思考摘要',detail:summaries[0],live:true,createdAt:stamp},
     {bubbleId:'tool',kind:'tool',label:'read_file',detail:'fixture.txt',status:'loading',createdAt:stamp},
     {bubbleId:'summary-b',kind:'think',label:'思考摘要',detail:summaries[1],live:true,createdAt:stamp},
    ];window.__emitMirror();
   },summaries);
   await page.waitForFunction(summaries=>{
    const text=document.querySelector('.linger-ui-mirror-live')?.textContent||'';
    return summaries.every(summary=>text.includes(summary));
   },{timeout:3000},summaries);
  }
  const layout=await page.$$eval('.linger-ui-mirror-live .linger-ui-mirror__step--think .linger-ui-mirror__detail',nodes=>nodes.map(node=>({
   text:node.textContent,maxHeight:getComputedStyle(node).maxHeight,clamp:getComputedStyle(node).webkitLineClamp,
   height:node.clientHeight,scrollHeight:node.scrollHeight,
  })));
  assert.equal(layout.length,2);
  for(const [index,row] of layout.entries()){
   assert.equal(row.text,summaries[index]);assert.equal(row.maxHeight,'none');assert.equal(row.clamp,'none');
   assert.ok(row.height>100,'Long summary should display more than three lines');
   assert.ok(row.scrollHeight<=row.height+2,'Summary text must not be clipped');
  }
  assert.deepEqual(errors,[]);
  console.log('Shipped PC app: two simultaneous summaries keep every character across five updates; all lines visible; no page errors.');
 }finally{await browser.close();server.close();server.closeAllConnections();}
})().catch(error=>{console.error(error.stack);server.close();server.closeAllConnections();process.exitCode=1;});
