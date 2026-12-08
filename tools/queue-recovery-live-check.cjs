'use strict';
// Opt-in verification of the exact backend; no emulation or viewport writes.
const fs=require('node:fs'),path=require('node:path'),crypto=require('node:crypto');
const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
const expectedPort=Number(process.env.LINGER_BRIDGE_PORT||JSON.parse(fs.readFileSync(path.join(process.env.APPDATA,'com.linger.app/instance-release.json'),'utf8')).port);
const target='chatgpt-01a1aab6-0c4b-79e3-b48d-0da440773dae';
const out=path.resolve(__dirname,'../.linger-recon/queue-repair-20261106');
(async()=>{const browser=await puppeteer.connect({browserURL:'http://127.0.0.1:9336',defaultViewport:null});
try{let page;for(const candidate of await browser.pages())if(candidate.url()==='http://tauri.localhost/'&&await candidate.evaluate(async()=> (await __TAURI_INTERNALS__.invoke('get_state')).bridgePort).catch(()=>0)===expectedPort){page=candidate;break;}
if(!page)throw Error('Expected bridge '+expectedPort+' unavailable');
const data=await page.evaluate(async target=>{const state=await __TAURI_INTERNALS__.invoke('get_state'),store=(await import('/assets/sessionStore-CmvC1bsE.js')).t();const rows=store.outbox_by_session[target]||[];
return {bridgePort:state.bridgePort,viewport:[innerWidth,innerHeight,devicePixelRatio],active:state.activeSessionId,
  sessions:state.sessions.map(s=>({id:s.id,messages:(s.messages||[]).map(m=>({id:m.id,role:m.role,body:m.body||''}))})),
  target:state.sessions.find(s=>s.id===target),queue:JSON.parse(JSON.stringify(rows)),outbox:localStorage.getItem('linger.desktopOutbox.v1')};},target);
fs.mkdirSync(out,{recursive:true});
fs.writeFileSync(path.join(out,process.argv[2]||'live-before.json'),JSON.stringify(data,null,2));
const baseline=JSON.parse(fs.readFileSync(path.join(out,'live-before.json'),'utf8'));const text=data.queue[0]?.draft||baseline.queue[0]?.draft||'';console.log(JSON.stringify({bridgePort:data.bridgePort,sessions:data.sessions.length,messages:data.sessions.reduce((n,s)=>n+s.messages.length,0),queued:data.queue.map(q=>({deliveryId:q.deliveryId,error:q.sendError,unknown:q.deliveryUnknown})),acceptedCopies:(data.target?.messages||[]).filter(m=>m.role==='user'&&m.body.trim()===text.trim()).length,viewport:data.viewport}));
}finally{browser.disconnect();}})().catch(e=>{console.error(e);process.exitCode=1;});
