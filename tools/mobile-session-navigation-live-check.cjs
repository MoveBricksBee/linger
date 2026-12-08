// Read-only asset verification for the intended native instance and its configured relay.
'use strict';
const fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto'),assert=require('node:assert/strict');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const before=process.argv.includes('--before');
const hash=bytes=>crypto.createHash('sha256').update(bytes).digest('hex');
(async()=>{
 const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
 try{
  const bridgePort=Number(fs.readFileSync(path.join(process.env.USERPROFILE,'.cursor/linger-bridge.port'),'utf8').trim());
  let inventory;
  for(const page of await browser.pages()){
   if(!/^http:\/\/tauri\.localhost\/(?:index.html)?$/.test(page.url()))continue;
   const info=await page.evaluate(async()=>{
    const invoke=window.__TAURI_INTERNALS__.invoke;
    const state=await invoke('get_state'),mobile=await invoke('mobile_sync_status');
    const native=await invoke('plugin:window|inner_size',{label:window.__TAURI_INTERNALS__.metadata.currentWindow.label});
    return{bridgePort:state.bridgePort,sessions:state.sessions.length,messages:state.sessions.reduce((n,s)=>n+(s.messages?.length||0),0),boundPort:mobile.boundPort,running:mobile.running,
     relayConfigured:mobile.relay?.configured,relayOnline:mobile.relay?.online,remoteUrl:mobile.relay?.remoteUrl,
     viewport:{width:innerWidth,height:innerHeight,dpr:devicePixelRatio,native},
     viewportFits:Math.abs(innerWidth*devicePixelRatio-native.width)<=3&&Math.abs(innerHeight*devicePixelRatio-native.height)<=3};
   });
   if(info.bridgePort===bridgePort){inventory=info;break;}
  }
  assert.ok(inventory,'Select intended instance by backend bridgePort');
  assert.equal(inventory.running,true,'Local mobile service is running');
  const bases=[{name:'direct',url:'http://127.0.0.1:'+inventory.boundPort}];
  if(inventory.relayConfigured&&inventory.remoteUrl)bases.push({name:'relay',url:new URL(inventory.remoteUrl).origin});
  const sources=Object.fromEntries(['app.js','app.css'].map(name=>[name,hash(fs.readFileSync(path.join(__dirname,'../src-tauri/src/mobile/web',name)))]));
  const checks=await Promise.all(bases.flatMap(base=>Object.keys(sources).map(async name=>{
   const response=await fetch(base.url+'/'+name,{signal:AbortSignal.timeout(15000),cache:'no-store'});
   assert.equal(response.status,200,base.name+' '+name+' is served');
   const loaded=hash(Buffer.from(await response.arrayBuffer()));
   if(!before)assert.equal(loaded,sources[name],base.name+' serves the tested '+name);
   return{service:base.name,asset:name,loadedHash:loaded,sourceHash:sources[name],exactSourceMatch:loaded===sources[name],version:response.headers.get('x-linger-phone-version')};
  })));
  // The desktop window may be minimized/hidden during phone use. Record its metrics;
  // phone asset verification must not resize it or depend on desktop visibility.
  const report={ok:true,before,checkedAt:new Date().toISOString(),inventory,checks,promptsSent:0,nativeViewportChanged:false};
  const output=path.resolve(__dirname,'../.linger-recon/mobile-session-navigation',before?'assets-before.json':'assets-installed.json');
  fs.mkdirSync(path.dirname(output),{recursive:true});fs.writeFileSync(output,JSON.stringify(report,null,2));console.log(JSON.stringify(report));
 }finally{await browser.disconnect();}
})().catch(error=>{console.error(error);process.exitCode=1;});
