// Shared PC/phone viewer: full history, full Unicode bodies, update bursts and text safety.
'use strict';
const fs=require('node:fs'), path=require('node:path'), http=require('node:http'), assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const vm=require('node:vm');
const shell=fs.readFileSync(path.join(__dirname,'../frontend/assets/AppShell-BD2qs8dX.js'),'utf8');
const toolbar=shell.slice(shell.indexOf('var LingerChatMirrorToggle ='),shell.indexOf('/** 与后端 `modes::MODE_REFUND`'));
for(const session of [{id:'mcp-test',platform:'chatgpt'},{id:'chatgpt-test'},{id:'mcp-test',payload:{platform:'chatgpt'}}]){
 const on={value:true};
 const context={_0x1fdda1:x=>x,_0x36158c:()=>({active_session:session}),_0x2a5422:(tag,props,kids)=>({tag,props,kids}),lingerChatMirrorOn:on};
 const component=vm.runInNewContext(toolbar+';LingerChatMirrorToggle',context);
 const render=component.setup();
 const node=render();
 assert.equal(node.kids.length,1,'PC toolbar retains only the live mirror toggle');
 const entry=node.kids[0];
 assert.equal(entry.props['data-mirror-archive'],undefined,'Separate history entry is removed');
 assert.ok(entry.kids.some(k=>k.props?.class==='bx bx-pulse'));
 entry.props.onClick();assert.equal(on.value,false);
 assert.equal(render().kids[0].props.class,'linger-ui-toolbar-btn');
 render().kids[0].props.onClick();assert.equal(on.value,true);
}
const script=fs.readFileSync(path.join(__dirname,'../frontend/assets/linger-mirror-history.js'),'utf8');
let count=361, revision='1';
const long='FULL_START\n'+'字🦅'.repeat(22000)+'\n<img src=x onerror=alert(1)>\nTAIL_SENTINEL';
const calls=[];
const server=http.createServer(async(req,res)=>{
 if(req.url==='/viewer.js'){res.setHeader('Content-Type','text/javascript');return res.end(script);}
 if(req.url==='/api'){
  let raw='';for await(const chunk of req)raw+=chunk;
  const q=JSON.parse(raw);calls.push(q);res.setHeader('Content-Type','application/json');
  if(q.kind==='body'){
   if(q.revision && q.revision!==revision){res.statusCode=400;return res.end(JSON.stringify({ok:false,error:'步骤内容已更新，请刷新正文'}));}
   const chars=Array.from(q.bubbleId==='s0'?(revision==='1'?long:'UPDATED_END'):'body-'+q.bubbleId);
   const offset=q.offset||0, next=Math.min(chars.length,offset+16000);
   return res.end(JSON.stringify({text:chars.slice(offset,next).join(''),nextOffset:next,totalChars:chars.length,done:next===chars.length,revision}));
  }
  const end=q.before?Number(q.before.slice(1)):count,start=Math.max(0,end-100);
  return res.end(JSON.stringify({composerId:q.composerId,totalSteps:count,hasMore:start>0,before:'s'+start,
   steps:Array.from({length:end-start},(_,j)=>({bubbleId:'s'+(start+j),sequence:start+j,kind:'text',label:'进度',detail:'preview',createdAt:'2026-10-23T00:00:00Z',revision})),
   watched:(q.watch || []).map(id=>({bubbleId:id,sequence:Number(id.slice(1)),kind:'text',label:'进度',detail:'preview',createdAt:'2026-10-23T00:00:00Z',revision}))}));
 }
 res.end(`<!doctype html><meta charset=utf-8><script src=/viewer.js></script><button id=pc>PC</button><button id=phone>手机</button><script>
 const transport=q=>fetch('/api',{method:'POST',body:JSON.stringify(q)}).then(r=>r.json());
 window.__TAURI_INTERNALS__={invoke:(name,args)=>{if(name!=='mirror_archive'||args.payload)throw Error('Incorrect native IPC contract');return transport(args)}};
 document.getElementById('pc').onclick=()=>lingerMirrorArchive.open('session',q=>__TAURI_INTERNALS__.invoke('mirror_archive',q));
 document.getElementById('phone').onclick=()=>lingerMirrorArchive.open('session',transport);
 </script>`);
});
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{
  for(const mode of ['pc','phone']){
   count=361;revision='1';
   const page=await browser.newPage(), errors=[];page.on('pageerror',e=>errors.push(e.message));
   await page.setViewport(mode==='pc'?{width:1280,height:900}:{width:390,height:844,isMobile:true});
   await page.goto('http://127.0.0.1:'+server.address().port);await page.click('#'+mode);
   await page.waitForFunction(()=>document.querySelectorAll('.archive-list details').length===100);
   await page.click('.archive-live');
   count=371; // New steps arriving while reading older history must not trap pagination.
   for(const expected of [200,300,361]){
    await page.click('.archive-older');
    await page.waitForFunction(n=>document.querySelectorAll('.archive-list details').length===n,{},expected);
   }
   assert.equal(await page.$eval('.archive-list details',n=>n.dataset.stepId),'s0');
   assert.equal(await page.$eval('.archive-older',n=>n.hidden),true);
   await page.$$eval('.linger-archive header button',nodes=>nodes[0].click());
   await page.waitForFunction(()=>document.querySelectorAll('.archive-list details').length===371);
   await page.$eval('[data-step-id="s0"]',n=>{n.open=true});
   await page.waitForFunction(()=>document.querySelector('[data-step-id="s0"] pre').textContent.length>0);
   while(!await page.$eval('[data-step-id="s0"] .archive-body-more',n=>n.hidden)){
    const previous=await page.$eval('[data-step-id="s0"] pre',n=>n.textContent.length);
    await page.$eval('[data-step-id="s0"] .archive-body-more',n=>n.click());
    await page.waitForFunction(n=>document.querySelector('[data-step-id="s0"] pre').textContent.length>n,{},previous);
   }
   assert.equal(await page.$eval('[data-step-id="s0"] pre',n=>n.textContent),long);
   assert.equal(await page.$$eval('.linger-archive img',nodes=>nodes.length),0,'Tool text must not become HTML');
   count=601;
   await page.click('.archive-live');
   await page.waitForFunction(()=>document.querySelectorAll('.archive-list details').length===601,{timeout:10000});
   assert.equal(await page.$$eval('.archive-list details',nodes=>new Set(nodes.map(n=>n.dataset.stepId)).size),601);
   revision='2';
   await page.waitForFunction(()=>!document.querySelector('[data-step-id="s0"] .archive-body-reload').hidden,{timeout:10000});
   await page.$eval('[data-step-id="s0"] .archive-body-reload',n=>n.click());
   await page.waitForFunction(()=>document.querySelector('[data-step-id="s0"] pre').textContent==='UPDATED_END');
   await page.$$eval('.linger-archive header button',nodes=>nodes.at(-1).click());
   await page.waitForFunction(()=>!document.querySelector('.linger-archive'));
   assert.deepEqual(errors,[]);await page.close();
   process.stdout.write(mode+': 601 history rows, complete Unicode body, burst backfill, updated body, safe rendering passed\n');
  }
  assert.ok(calls.some(q=>q.kind==='body' && q.offset>=32000),'Body beyond the old cap is fetched');
 }finally{await browser.close();server.close();}
})().catch(error=>{console.error(error.message);server.close();process.exitCode=1;});
