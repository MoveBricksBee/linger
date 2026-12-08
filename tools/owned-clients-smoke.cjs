// Exercise the shipped PC and phone clients with isolated IPC/HTTP fixtures.
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs'), path = require('node:path'), http = require('node:http');
const puppeteer = require(path.join(process.env.TEMP, 'linger-mobile-probe/node_modules/puppeteer-core'));
const settings = fs.readFileSync(path.join(__dirname, 'settings-smoke.cjs'), 'utf8');
const defaults = new Function(settings.slice(settings.indexOf('const settingsJson ='), settings.indexOf('const stubJs =')) + '\nreturn responses;')();
const pcRoot=path.join(__dirname,'../frontend'), mobileRoot=path.join(__dirname,'../src-tauri/src/mobile/web');
let engine='kiro';
let failModel=false,quotaMode='zero';
let runtimeStatuses={},pendingWaits=[];
const calls=[], streams=new Set();
const models=()=>['a','b'].map(id=>({id:engine+'-'+id,label:engine+' '+id,name:engine+' '+id,efforts:[]}));
const sessions={kiro:[],antigravity:[]};
for(const e of Object.keys(sessions)) sessions[e].push({id:e+'-existing',title:e+' existing',platform:e,workspace:'C:/projects/fixture',workspaceSource:'authoritative',messages:[{id:'owned-question',role:'user',body:'检查当前执行过程',ts:1}],messageCount:1,lastTs:Date.now(),preferredModel:e+'-a',[e+'Models']:['a','b'].map(id=>({id:e+'-'+id,name:e+' '+id,label:e+' '+id}))});
const quota=()=>{const value={percent:99,email:'wrong-cursor-account',kiro:{plan:'KIRO TEST',used:0,limit:2000,usedPercent:0,resetsAtLabel:'2026-11-01',updatedAt:Date.now()},antigravity:{model:'antigravity-a',plan:'Anti TEST',models:[{id:'antigravity-a',label:'anti quota',usedPercent:0,resetsAt:1793150000}],updatedAt:Date.now()}};if(quotaMode==='exhausted'){value.kiro.used=2000;value.kiro.usedPercent=100;value.antigravity.models[0].usedPercent=100;}if(quotaMode==='missing'){value.kiro={error:'fixture quota unavailable'};value.antigravity={error:'fixture quota unavailable'};}return value;};
const catalog=sid=>({ok:true,engine,model:sessions[engine].find(s=>s.id===sid)?.preferredModel||engine+'-a',modelLabel:engine+' a',models:models(),effort:'',params:[]});
const frame=view=>({sessions:sessions[engine],viewSessionId:view,activeSession:sessions[engine].find(s=>s.id===view)||null,
  waitSnapshot:{queueLength:pendingWaits.length,pendingWaits,front:pendingWaits[0]||null,sessionQueueCounts:Object.fromEntries(pendingWaits.map(p=>[p.sessionId,1])),sessionRuntimeStatuses:runtimeStatuses,sessionFronts:Object.fromEntries(pendingWaits.map(p=>[p.sessionId,p]))},composerLive:{},busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},
  bridgeConnected:true,antigravityPortUp:true,accountQuota:quota(),outbox:[],outboxCounts:{},ts:Date.now()});
function created(body){const id=engine+'-created-'+sessions[engine].length;sessions[engine].push({id,title:id,platform:engine,workspace:body.cwd,workspaceSource:'authoritative',preferredModel:body.model||engine+'-a',messages:[],messageCount:0,lastTs:Date.now()});return{ok:true,sessionId:id,draft:true};}
function pcStub(){
 const responses=structuredClone(defaults);responses.get_state={...responses.get_state,...frame(),activeSessionId:engine+'-existing'};
 responses.mobile_account_list={ok:true,revision:1,activeAccountId:'owned-fixture',recoveryRequired:false,accounts:[{id:'owned-fixture',userId:'fixture-user',email:'fixture@example.com',status:'saved'}]};
 return `localStorage.setItem('linger:client-engine',${JSON.stringify(engine)});window.__calls=[];window.__model=${JSON.stringify(catalog())};window.__failModel=false;window.__responses=${JSON.stringify(responses)};window.__listeners=[];window.__emit=(event,payload)=>{for(const listener of window.__listeners)if(listener.event===event)window['_cb'+listener.handler]?.({event,payload,id:listener.id});};let seq=1;
 window.__TAURI_INTERNALS__={invoke:async(cmd,payload={})=>{window.__calls.push([cmd,payload]);
 if(cmd==='plugin:event|listen'){const id=seq++;window.__listeners.push({...payload,id});return id;}
 if(cmd==='plugin:event|unlisten'){window.__listeners=window.__listeners.filter(item=>item.id!==payload.eventId);return null;}
 if(cmd==='linger_get_session_model')return structuredClone(window.__model);
 if(cmd==='linger_set_session_model'){if(window.__failModel)throw Error('fixture model rejected');window.__model.model=payload.model;window.__model.modelLabel=payload.model;return structuredClone(window.__model);}
 if(cmd==='linger_account_quota')return ${JSON.stringify(quota())};
 if(cmd==='linger_compose_catalog'||cmd==='linger_acp_compose_models'||cmd==='linger_get_antigravity_status')return ${JSON.stringify(catalog())};
 if(cmd==='linger_workspace_branches')return {};
 if(cmd==='linger_list_known_workspaces')return ['C:/projects/fixture'];
 if(cmd==='linger_create_acp_session'||cmd==='linger_create_antigravity_session'){const id=${JSON.stringify(engine)}+'-pc-new-'+seq++;return {ok:true,sessionId:id};}
 return structuredClone(window.__responses[cmd]??null);},transformCallback:cb=>{const id=seq++;window['_cb'+id]=cb;return id;},metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
}
const server=http.createServer(async(req,res)=>{
 const url=new URL(req.url,'http://localhost'), route=url.pathname; let raw='';for await(const chunk of req)raw+=chunk;const body=raw?JSON.parse(raw):{};
 const json=value=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(value));};
 if(route.startsWith('/api/'))calls.push({engine,route,method:req.method,body});
 if(route==='/api/connection')return json({ok:true,workspaceId:'owned-fixture',userId:'fixture-user',generation:1,capabilities:['workspace-guard-v1']});
 if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});streams.add(res);res.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');res.on('close',()=>streams.delete(res));return;}
 if(route==='/api/state')return json(frame(url.searchParams.get('view')));
 if(route==='/api/view')return json({ok:true,frame:frame(body.sessionId)});
 if(route==='/api/kiro/models'||route==='/api/antigravity/models')return json(catalog());
 if(route==='/api/kiro/create'||route==='/api/antigravity/create')return json(created(body));
 if(route==='/api/session-model'){const sid=body.sessionId||url.searchParams.get('sessionId');if(req.method==='POST'){if(failModel){res.statusCode=500;return json({ok:false,error:'fixture model rejected'});}sessions[engine].find(s=>s.id===sid).preferredModel=body.model;
   // Production pushes the persisted preference after a successful model save.
   for(const stream of streams)stream.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');
 }return json(catalog(sid));}
 if(route==='/api/mirror/subscribe'||route==='/api/mirror/get')return json({composerId:body.composerId||url.searchParams.get('composerId'),order:['tool'],steps:[{bubbleId:'tool',kind:'tool',label:'run_command',detail:'owned fixture execution',status:'completed',_ts:Date.now(),durationMs:1000,expandable:true}],totalSteps:1});
 if(route==='/api/reply')return json({ok:false,error:'fixture failed send'});
 if(route.startsWith('/api/'))return json({ok:true,commands:[],clients:[],steps:[]});
 const pc=route.startsWith('/pc/')||route.startsWith('/assets/'), root=pc?pcRoot:mobileRoot;const relative=route.startsWith('/pc/')?route.slice(4):(route==='/'?'index.html':route.slice(1));
 const file=path.join(root,relative||'index.html');if(!file.startsWith(root+path.sep)||!fs.existsSync(file)){res.statusCode=404;return res.end();}
 res.setHeader('content-type',file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'text/html');let content=fs.readFileSync(file);
 if(pc&&(relative===''||relative==='index.html'))content=content.toString().replace('<head>','<head><script>'+pcStub()+'</script>');
 res.end(content);
});
(async()=>{
 await new Promise(r=>server.listen(0,'127.0.0.1',r));const origin='http://127.0.0.1:'+server.address().port;
 const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
 try{for(engine of (process.env.OWNED_TEST_ENGINE?[process.env.OWNED_TEST_ENGINE]:['kiro','antigravity'])){
   failModel=false;quotaMode='zero';
   let page=await browser.newPage(),errors=[];page.setDefaultTimeout(20000);page.on('pageerror',e=>errors.push(e.message));await page.setViewport({width:1280,height:820});
   await page.goto(origin+'/pc/',{waitUntil:'networkidle2'});await page.waitForSelector('.linger-ui-composer__model').catch(async error=>{console.error({engine,errors,diagnostic:await page.evaluate(()=>({body:document.body.textContent.slice(-1800),calls:window.__calls?.slice(-8)}))});throw error});
   await page.click('.linger-ui-composer__model');await page.waitForSelector('[data-session-model="'+engine+'-b"]');await page.click('[data-session-model="'+engine+'-b"]');
   await page.waitForFunction(id=>window.__calls.some(([cmd,p])=>cmd==='linger_set_session_model'&&p.model===id),{},engine+'-b');
   const savedChip=await page.$eval('.linger-ui-composer__model',n=>n.textContent);
   await page.evaluate(()=>window.__failModel=true);
   if(!await page.$('[data-session-model="'+engine+'-a"]'))await page.click('.linger-ui-composer__model');
   await page.waitForSelector('[data-session-model="'+engine+'-a"]');
   await page.$eval('[data-session-model="'+engine+'-a"]',n=>n.click());
   await page.waitForFunction(()=>document.body.textContent.includes('fixture model rejected'));
   assert.equal(await page.$eval('.linger-ui-composer__model',n=>n.textContent),savedChip,'PC rejected model must preserve prior selection');
   await page.evaluate(()=>window.__failModel=false);
   await page.evaluate(e=>window[e==='kiro'?'lingerOpenKiroCompose':'lingerOpenAntigravityCompose']({paths:['C:/projects/fixture'],preferred:'C:/projects/fixture'}),engine);
   await page.waitForFunction(()=>Array.from(document.querySelectorAll('.linger-compose__select-label')).some(n=>n.textContent.includes(' a')));
   await page.evaluate(()=>{const node=Array.from(document.querySelectorAll('.linger-compose__select-label')).find(n=>n.textContent.includes(' a'));node.closest('button').click();});
   await page.waitForSelector('.linger-compose__menu:not([hidden])');
   await page.evaluate(e=>{const button=Array.from(document.querySelectorAll('.linger-compose__menu button')).find(n=>n.textContent.includes(e+' b'));if(!button)throw Error('Model B missing');button.click();},engine);
   await page.waitForFunction(()=>{const n=document.querySelector('.linger-compose .linger-btn-pri');const r=n.getBoundingClientRect();return document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)?.closest('button')===n;}).catch(async error=>{console.error(await page.evaluate(()=>{const n=document.querySelector('.linger-compose .linger-btn-pri'),r=n.getBoundingClientRect();return {rect:r.toJSON(),disabled:n.disabled,hit:document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)?.outerHTML.slice(0,400),root:document.querySelector('.linger-compose-overlay').outerHTML.slice(0,200)};}));throw error;});
   await page.$eval('.linger-compose .linger-btn-pri',n=>n.click());
   await page.waitForFunction(()=>window.__calls.some(([cmd])=>cmd==='linger_create_acp_session'||cmd==='linger_create_antigravity_session')).catch(async error=>{console.error(JSON.stringify(await page.evaluate(()=>({text:document.querySelector('.linger-compose')?.textContent.slice(-600),calls:window.__calls.slice(-8).map(x=>x[0])}))),errors);throw error;});
   const pcCalls=await page.evaluate(()=>window.__calls);const create=pcCalls.find(([cmd])=>cmd==='linger_create_acp_session'||cmd==='linger_create_antigravity_session');
   assert.equal(create[1].model,engine+'-b');assert.equal(create[1].cwd,'C:/projects/fixture');
   assert.ok(!pcCalls.some(([cmd])=>cmd==='linger_grok_compose_models'),'Owned client must not query Grok catalog');
   assert.deepEqual(errors,[]);await page.close();
   page=await browser.newPage();errors=[];page.setDefaultTimeout(20000);page.on('pageerror',e=>errors.push(e.message));await page.setViewport({width:390,height:844,isMobile:true});
   await page.evaluateOnNewDocument(e=>{const scope=JSON.stringify([location.origin,'fixture-user','owned-fixture']);localStorage.setItem('linger.partition.'+scope+'.linger.mobile.clientEngine.v1',e);},engine);await page.goto(origin+'/#k=fixture',{waitUntil:'domcontentloaded'});
   await page.waitForSelector('[data-session-id="'+engine+'-existing"]');const tap=s=>page.$eval(s,n=>n.click());
   await tap('#quota-bar .quota-icon');const quotaText=await page.$eval('#quota-bar',n=>n.textContent);assert.ok(!quotaText.includes('wrong-cursor')&&!quotaText.includes('99%'));assert.ok(quotaText.includes(engine==='kiro'?'0 / 2000':'0%'));
   await tap('#quota-bar .quota-icon');await tap('.group-add');await page.waitForSelector('#compose-sheet:not([hidden])');
   await page.waitForFunction(()=>!document.getElementById('compose-grok-model-peek').hidden&&!document.getElementById('compose-grok-model-peek').disabled);
   await tap('#compose-grok-model-peek');await page.waitForSelector('#compose-model-sheet:not([hidden])');await tap('#compose-model-list [data-model="'+engine+'-b"]');
   if(await page.$eval('#compose-model-sheet',n=>!n.hidden))await tap('#compose-model-close');
   await tap('#compose-send');await page.waitForSelector('#chat-screen:not([hidden])');
   const request=calls.filter(c=>c.engine===engine&&c.route==='/api/'+engine+'/create').at(-1);assert.equal(request.body.model,engine+'-b');assert.equal(request.body.cwd,'C:/projects/fixture');
   await tap('#model-peek');await page.waitForSelector('#session-model-body [data-model="'+engine+'-a"]');await tap('#session-model-body [data-model="'+engine+'-a"]');
   await page.waitForFunction(()=>document.getElementById('model-peek').textContent.includes(' a'));if(await page.$eval('#session-model-sheet',n=>!n.hidden))await tap('#session-model-close');
   const savedMobileChip=await page.$eval('#model-peek',n=>n.textContent);failModel=true;
   await tap('#model-peek');await page.waitForSelector('#session-model-body [data-model="'+engine+'-b"]');await tap('#session-model-body [data-model="'+engine+'-b"]');
   await page.waitForFunction(()=>document.body.textContent.includes('fixture model rejected'));
   assert.equal(await page.$eval('#model-peek',n=>n.textContent),savedMobileChip,'Phone rejected model must preserve prior selection');failModel=false;
   if(await page.$eval('#session-model-sheet',n=>!n.hidden))await tap('#session-model-close');
   assert.equal(await page.$('#mirror-btn, #mirror-sheet'),null);
   assert.ok(calls.some(call=>call.route==='/api/mirror/subscribe'),'Phone execution subscribes automatically');
   await tap('#back-btn');
   quotaMode='exhausted';for(const stream of streams)stream.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');
   await page.waitForFunction(()=>document.getElementById('quota-bar').classList.contains('full'));
   quotaMode='missing';for(const stream of streams)stream.write('event: state\ndata: '+JSON.stringify(frame())+'\n\n');
   await page.waitForFunction(()=>document.getElementById('quota-bar').classList.contains('error'));
   await tap('#quota-bar .quota-icon');assert.ok((await page.$eval('#quota-bar',n=>n.textContent)).includes('fixture quota unavailable'));
   assert.deepEqual(errors,[]);await page.close();console.log(engine+' PC/phone passed: model, compose model, project creation, mirror, real-zero quota, isolation, no page errors');
 }}finally{for(const stream of streams)stream.end();await browser.close();await new Promise(r=>server.close(r));}
})().catch(e=>{console.error(e.stack);process.exitCode=1;});
