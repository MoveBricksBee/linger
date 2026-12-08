'use strict';
// Shipped PC/phone views: a three-hour turn stays replying, then its exact row
// becomes ready. All HTTP, SSE and desktop events are isolated from real tasks.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const source=fs.readFileSync(path.join(__dirname,'owned-clients-smoke.cjs'),'utf8');
const prefix=source.slice(0,source.indexOf('(async()=>'));
const engines=['cursor','grok','grok-bot','chatgpt','claude','kiro','antigravity'];
(async()=>{
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true});
 try{for(const engine of (process.env.LONG_STATUS_ENGINE?[process.env.LONG_STATUS_ENGINE]:engines)){
  const setup=prefix.replace("let engine='kiro';",'let engine='+JSON.stringify(engine)+';')
   .replace('const sessions={kiro:[],antigravity:[]};','const sessions='+JSON.stringify(Object.fromEntries(engines.map(e=>[e,[]])))+';');
  const fixture=new Function('require','__dirname',setup+`
   return {server,streams,frame,setStatus(status){
    const id=engine+'-existing',since=Date.now()-3*60*60*1000;
    runtimeStatuses={[id]:{status,label:status==='replying'?'回复中':'等待回复',since,turnId:'long-original-turn',title:engine+' long task'}};
    pendingWaits=status==='waitingUser'?[{requestId:'completed-original-turn',sessionId:id,message:'original long task completed',followups:[],enqueuedAt:Date.now(),deadlineMs:0,progressTotalMs:0,expiresAt:null,renewCount:0,images:[],index:0}]:[];
    if(status==='waitingUser')sessions[engine][0].messages=[{id:'final-original-turn',role:'assistant',body:'original long task completed',ts:Date.now()}];
   }};`)(require,__dirname);
  fixture.setStatus('replying');
  await new Promise(resolve=>fixture.server.listen(0,'127.0.0.1',resolve));
  const origin='http://127.0.0.1:'+fixture.server.address().port,id=engine+'-existing';
  const pc=await browser.newPage(),phone=await browser.newPage(),errors=[];
  for(const page of [pc,phone]){page.setDefaultTimeout(15000);page.on('pageerror',error=>errors.push(error.message));page.on('dialog',dialog=>dialog.dismiss());}
  try{
   await pc.setViewport({width:1280,height:820});
   await phone.setViewport({width:390,height:844,isMobile:true});
   await phone.evaluateOnNewDocument(e=>{const scope=JSON.stringify([location.origin,'fixture-user','owned-fixture']);localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1',e);},engine);
   await pc.goto(origin+'/pc/',{waitUntil:'domcontentloaded'});
   await phone.goto(origin+'/#k=fixture',{waitUntil:'domcontentloaded'});
   await pc.waitForSelector('[data-session-id="'+id+'"] .linger-ui-sidebar__item-status--replying');
   await phone.waitForSelector('.session-item.is-replying[data-session-id="'+id+'"]');
   assert.equal(await phone.$eval('.session-item[data-session-id="'+id+'"]',n=>n.classList.contains('is-offline')),false);
   fixture.setStatus('waitingUser');
   const ready=fixture.frame();
   await pc.evaluate(frame=>{window.__responses.get_state=frame;window.__emit('linger:state',frame);},ready);
   for(const stream of fixture.streams)stream.write('event: state\ndata: '+JSON.stringify(ready)+'\n\n');
   await pc.waitForFunction(id=>Array.from(document.querySelectorAll('[data-session-id="'+id+'"]')).some(row=>row.textContent.includes('等待回复')&&!row.querySelector('.linger-ui-sidebar__item-status--replying')),{polling:'mutation'},id);
   await phone.waitForSelector('.session-item.is-waiting[data-session-id="'+id+'"]');
   assert.equal(await phone.$$eval('.session-item',rows=>rows.length),1,'completion must reuse the original phone row');
   assert.equal(await pc.$$eval('.linger-ui-sidebar__item[data-session-id]',rows=>rows.length),1,'completion must reuse the original PC row');
   assert.deepEqual(errors,[]);
   console.log(engine+' PC/phone: three-hour replying -> original row waiting, no false offline or extra session');
  }catch(error){console.error(JSON.stringify({engine,errors,pc:await pc.evaluate(()=>({text:document.body.textContent.replace(/\s+/g,' ').slice(0,1800),activation:window.__responses.get_activation_status,rows:Array.from(document.querySelectorAll('[data-session-id]')).map(n=>({id:n.dataset.sessionId,text:n.textContent.slice(0,120)})),listeners:window.__listeners,calls:window.__calls?.map(c=>c[0])})),phone:await phone.evaluate(()=>({rows:Array.from(document.querySelectorAll('.session-item')).map(n=>({id:n.dataset.sessionId,className:n.className})),text:document.body.textContent.replace(/\s+/g,' ').slice(0,700)}))},null,2));throw error;
  }finally{await pc.close();await phone.close();for(const stream of fixture.streams)stream.end();fixture.server.closeAllConnections();await new Promise(resolve=>fixture.server.close(resolve));}
 }}finally{await browser.close();}
})().catch(error=>{console.error(error.stack);process.exitCode=1;});
