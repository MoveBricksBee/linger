// Shipped Vue UI over the compact desktop state wire contract.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const fixture=fs.readFileSync(path.join(__dirname,'desktop-input-smoke.cjs'),'utf8');
const {server,stub}=new Function('require','__dirname',fixture.slice(0,fixture.indexOf('(async()=>{'))+'\nreturn {server,stub};')(require,__dirname);
const compact=`
window.__wire=[];window.__skipNextState=false;
window.__responses.get_state.sessions[1].messages=[{id:'large-history',role:'assistant',ts:1,body:'inactive-'+'.'.repeat(2000000)}];
const originalInvoke=__TAURI_INTERNALS__.invoke;
let sequence=0,previous=null;const epoch='compact-fixture',history=[];
const clone=value=>structuredClone(value);
const hash=value=>{let n=2166136261;for(const char of JSON.stringify(value))n=Math.imul(n^char.charCodeAt(0),16777619);return (n>>>0).toString(16);};
const summary=row=>{const {messages,...meta}=row;return {...meta,messageCount:messages.length,messageRevision:hash(messages)};};
const baseline=()=>{const state=clone(__responses.get_state);state.sessions=state.sessions.map(row=>({...summary(row),messages:row.messages}));if(!previous)previous=clone(__responses.get_state);return {desktopSync:{kind:'snapshot',epoch,sequence},state};};
window.__emitState=()=>{
 const current=clone(__responses.get_state),old=previous||{sessions:[]},rootPatch={},removedFields=[];
 for(const [key,value]of Object.entries(current))if(key!=='sessions'&&JSON.stringify(value)!==JSON.stringify(old[key]))rootPatch[key]=value;
 const oldRows=new Map(old.sessions.map(row=>[row.id,row])),sessionUpserts=[],messagePatches=[];
 for(const row of current.sessions){
  const before=oldRows.get(row.id);
  if(!before||JSON.stringify(summary(before))!==JSON.stringify(summary(row)))sessionUpserts.push(summary(row));
  if(!before||hash(before.messages)!==hash(row.messages)){
   const known=new Map((before?.messages||[]).map(message=>[message.id,JSON.stringify(message)]));
   messagePatches.push({sessionId:row.id,order:row.messages.map(message=>message.id),upserts:row.messages.filter(message=>known.get(message.id)!==JSON.stringify(message))});
  }
 }
 const frame={desktopSync:{kind:'delta',epoch,baseSequence:sequence,sequence:++sequence},rootPatch,removedFields,
  sessionUpserts,messagePatches,sessionOrder:current.sessions.map(row=>row.id),removedSessions:old.sessions.filter(row=>!current.sessions.some(next=>next.id===row.id)).map(row=>row.id)};
 previous=current;history.push(frame);__wire.push(JSON.stringify(frame));
 if(__skipNextState){__skipNextState=false;return;}
 for(const [id,row]of listeners)if(row.event==='linger:state')window['_cb'+row.handler]({event:row.event,id,payload:clone(frame)});
};
__TAURI_INTERNALS__.invoke=async(cmd,args)=>{
 if(cmd==='get_desktop_state'){
  __calls.push([cmd,args]);
  return args?.knownEpoch===epoch?{desktopSync:{kind:'batch'},frames:clone(history.filter(frame=>frame.desktopSync.sequence>args.knownSequence))}:baseline();
 }
 return originalInvoke(cmd,args);
};`;
(async()=>{
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
 try{
  const page=await browser.newPage(),errors=[];page.on('pageerror',e=>errors.push(e.message));
  await page.setRequestInterception(true);
  page.on('request',request=>request.url().endsWith('/fixture.js')?request.respond({status:200,contentType:'text/javascript',body:stub+compact}):request.continue());
  await page.setViewport({width:1280,height:820});
  await page.goto('http://127.0.0.1:'+server.address().port,{waitUntil:'networkidle2'});
  await page.waitForSelector('.linger-ui-composer__editable');
  await page.waitForFunction(()=>document.querySelector('.linger-ui-msgs')?.textContent.includes('History 79'));
  await page.evaluate(()=>{
   __responses.get_state.sessions[0].messages.push({id:'delta-reply',role:'assistant',ts:Date.now(),body:'增量回复甲\n\n![dot](data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jQ1sAAAAASUVORK5CYII=)'});__emitState();
  });
  await page.waitForFunction(()=>document.querySelector('[data-linger-message-id="delta-reply"]')?.textContent.includes('增量回复甲'));
  await page.waitForSelector('[data-linger-message-id="delta-reply"] img');
  const sizes=await page.evaluate(()=>{
   __wire.length=0;
   for(let i=0;i<8;i++){__responses.get_state.bridgeConnected=!__responses.get_state.bridgeConnected;__emitState();}
   return __wire.map(text=>({bytes:text.length,hasBody:JSON.parse(text).messagePatches.length>0,hasImage:text.includes('base64')}));
  });
  assert.ok(sizes.every(row=>row.bytes<4000&&!row.hasBody&&!row.hasImage),'Status pushes never resend history or images');
  await page.evaluate(()=>{const row=__responses.get_state.sessions[0].messages.find(row=>row.id==='delta-reply');row.body=row.body.replace('回复甲','回复乙');__emitState();});
  await page.waitForFunction(()=>document.querySelector('[data-linger-message-id="delta-reply"]')?.textContent.includes('增量回复乙'));
  // Simulate one missed event, then verify a baseline recovers the real Vue UI.
  await page.evaluate(()=>{__skipNextState=true;__responses.get_state.sessions[0].title='missed rename';__emitState();__responses.get_state.sessions[0].messages.push({id:'after-gap',role:'assistant',ts:Date.now(),body:'漏帧后正文完整'});__emitState();});
  await page.waitForFunction(()=>document.querySelector('[data-linger-message-id="after-gap"]')?.textContent.includes('漏帧后正文完整'));
  await page.evaluate(()=>{__responses.get_state.sessions[0].messages=__responses.get_state.sessions[0].messages.filter(row=>row.id!=='delta-reply');__emitState();});
  await page.waitForFunction(()=>!document.querySelector('[data-linger-message-id="delta-reply"]'));
  await page.$eval('.linger-ui-sidebar__item[data-session-id="input-b"]',node=>node.click());
  await page.waitForFunction(()=>document.querySelector('.linger-ui-msgs')?.textContent.includes('inactive-'));
  await page.$eval('.linger-ui-sidebar__item[data-session-id="input-a"]',node=>node.click());
  await page.waitForFunction(()=>document.querySelector('[data-linger-message-id="after-gap"]'));
  const calls=await page.evaluate(()=>({legacy:__calls.filter(([cmd])=>cmd==='get_state').length,baselines:__calls.filter(([cmd,args])=>cmd==='get_desktop_state'&&!args?.knownEpoch).length}));
  assert.equal(calls.legacy,0);assert.ok(calls.baselines>=2,'Missed event recovered through a baseline');
  assert.deepEqual(errors,[]);
  console.log(JSON.stringify({ok:true,statusWireBytes:sizes.map(row=>row.bytes),...calls,tests:'image, same-length edit, deletion, 2 MB inactive history, switching and dropped-frame recovery'}));
 }finally{await browser.close();server.close();server.closeAllConnections();}
})().catch(error=>{console.error(error);process.exitCode=1;server.close();server.closeAllConnections();});
