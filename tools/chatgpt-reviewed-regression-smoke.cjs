// Reviewed dual-transport regressions against a fixed source tree. Private fixtures only.
'use strict';
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path'),vm=require('node:vm'),http=require('node:http'),crypto=require('node:crypto');
const option=name=>{const at=process.argv.indexOf('--'+name);return at<0?null:process.argv[at+1];};
const filters=(option('case')||'').split(',').filter(Boolean);
const earlyActiveOnly=process.argv.includes('--early-active-only');
const vmOnly=process.argv.includes('--vm-only');
const repo=path.resolve(__dirname,'..'),source=path.resolve(option('source-root')||process.env.LINGER_REVIEW_SOURCE_ROOT||repo);
const out=path.resolve(option('output')||path.join(repo,'.linger-recon/dual-transport-implementation/reviewed-ui-tests'),'run-'+Date.now());fs.mkdirSync(out,{recursive:true});
const read=file=>fs.readFileSync(path.join(source,file),'utf8');
const helper=read('frontend/assets/linger-outbox-dispatch.js'),shell=read('frontend/assets/AppShell-BD2qs8dX.js'),storeSource=read('frontend/assets/sessionStore-CmvC1bsE.js');
const report={passed:false,sourceRoot:source,caseFilters:filters,earlyActiveOnly,fullSuite:!filters.length&&!earlyActiveOnly&&!vmOnly,helperSha256:crypto.createHash('sha256').update(helper).digest('hex'),storeSha256:crypto.createHash('sha256').update(storeSource).digest('hex'),checks:[],modelTurnsStarted:0,productionConnections:0};
const clean=v=>JSON.parse(JSON.stringify(v));
function range(text,start,end){const a=text.indexOf(start),b=text.indexOf(end,a);assert.ok(a>=0&&b>a,'shipped function boundary '+start);return text.slice(a,b);}
async function checked(name,fn){if(filters.length&&!filters.some(filter=>name.includes(filter)))return;console.log('BEGIN '+name);try{await fn();report.checks.push({name,passed:true});console.log('PASS '+name);}catch(e){report.checks.push({name,passed:false,error:String(e.stack||e)});console.error('FAIL '+name+' '+e.message);}}
function queueFixture(){
  let now=1000,mode='busy',release;const timers=[],calls=[],saved=[],queries=[];
  const api=vm.runInNewContext(helper.replaceAll('export ','')+'\n({lingerDedicatedOutbox,lingerDispatchQueuedSend})',{
    Date:{now:()=>now},setTimeout:(fn,ms)=>timers.push({fn,ms}),clearTimeout:(id)=>{if(timers[id-1])timers[id-1].cancelled=true;},
  });
  const id='chatgpt-review',a={_key:'key-A',deliveryId:'delivery-A',draft:'A',type:'text'},b={_key:'key-B',deliveryId:'delivery-B',draft:'B',type:'text'};
  const store={sessions:[{id,platform:'chatgpt'}],active_session_id:id,outbox_by_session:{[id]:[a,b]},session_queue_counts:{[id]:1},session_fronts:{[id]:{parked:false}},session_runtime_statuses:{},
    persistOutbox(){saved.push(clean(this.outbox_by_session));return true;},isOutboxHeadEditing(){return false;},removeOutboxItem(id,key){this.outbox_by_session[id]=this.outbox_by_session[id].filter(item=>item._key!==key);},
    submitReply:async(...args)=>{calls.push(args);if(mode==='busy')return false;if(mode==='unknown')throw Object.assign(new Error('delivery_unknown'),{deliveryUnknown:true});if(mode==='pending')return new Promise(resolve=>release=resolve);return true;},
    replyDeliveryStatus:async(session,deliveryId)=>{queries.push([session,deliveryId]);return {ok:true,accepted:mode==='ok'};}};
  const flush=new Function('lingerDispatchQueuedSend','lingerSessionIsGrok','lingerSessionIsChatgpt','lingerSessionIsAcpCli','lingerSessionIsAntigravity',
    'var lingerGrokOutboxBusy={};'+range(shell,'async function lingerFlushGrokWaitOutbox(store) {','\nfunction lingerSessionMatchesClientEngine')+';return lingerFlushGrokWaitOutbox;')(
      api.lingerDispatchQueuedSend,()=>false,()=>true,()=>false,()=>false);
  return {api,id,a,b,store,calls,saved,timers,queries,flush,send:explicit=>api.lingerDispatchQueuedSend(store,id,()=>flush(store),explicit),mode:value=>mode=value,advance:ms=>now+=ms,finish:value=>release(value)};
}
async function vmChecks(){
  await checked('R4 actual dispatcher and AppShell keep [A,B] FIFO/IDs across false and reentry',async()=>{
    const f=queueFixture();assert.equal(await f.flush(f.store),false);for(let i=0;i<8;i++)await f.flush(f.store);
    assert.equal(f.calls.length,1);assert.deepEqual(f.store.outbox_by_session[f.id],[f.a,f.b]);assert.equal(f.timers[0].ms,4000);
    f.advance(4000);await f.timers[0].fn();await new Promise(setImmediate);assert.deepEqual(f.calls.map(v=>v.slice(1,3)),[['A','delivery-A'],['A','delivery-A']]);
    f.advance(4000);f.mode('pending');const pending=f.flush(f.store);await f.flush(f.store);await f.send(true);assert.equal(f.calls.length,3);
    assert.equal(f.saved.at(-1)[f.id][0].deliveryUnknown,true);f.store.removeOutboxItem(f.id,'key-A');f.finish(true);await pending;
    assert.deepEqual(f.store.outbox_by_session[f.id],[f.b],'exact _key completion must not remove B after withdrawal');
  });
  await checked('R4 unknown pauses automation and same-ID explicit reconciliation before B',async()=>{
    const f=queueFixture();f.mode('unknown');await f.flush(f.store);for(let i=0;i<8;i++){f.advance(5000);await f.flush(f.store);await f.send();}
    assert.equal(f.calls.length,1);assert.equal(f.a.deliveryUnknown,true);assert.deepEqual(f.store.outbox_by_session[f.id],[f.a,f.b]);
    f.mode('ok');assert.equal(await f.send(true),true);assert.deepEqual(f.queries,[[f.id,'delivery-A']]);
    await f.flush(f.store);assert.deepEqual(f.calls.map(v=>v[1]),['A','B']);
  });
  await checked('R4 an active session with a changed lifecycle holds old queued replies',async()=>{
    const f=queueFixture();f.mode('ok');f.a.lifecycleRevision=2;f.b.lifecycleRevision=2;
    const session=f.store.sessions[0];session.chatgptLifecycle={state:'active',revision:3,automationPausePending:3};
    assert.equal(await f.send(true),false);
    session.chatgptLifecycle.automationPausePending=null;
    assert.equal(await f.flush(f.store),false);
    assert.equal(f.calls.length,0);
    assert.equal(await f.send(true),true);
    assert.deepEqual(f.calls[0].slice(1),['A','delivery-A',0,3]);
    assert.equal(await f.flush(f.store),false);
    assert.equal(f.calls.length,1);
  });
  await checked('R4 legacy gate blocks only unverified legacy entries, ordinary new intent drains',async()=>{
    const f=queueFixture();f.a.legacyDeliveryUnverified=true;f.mode('ok');assert.equal(await f.send(true),false);assert.equal(f.calls.length,0);
    f.store.removeOutboxItem(f.id,f.a._key);assert.equal(await f.send(),true);assert.equal(f.calls[0][2],'delivery-B');
  });
  await checked('R4 storage failure pauses actual dispatcher before IPC and preserves the original intent for retry',async()=>{
    const f=queueFixture();f.mode('ok');f.store.persistOutbox=()=>false;
    assert.equal(await f.send(),false);assert.equal(f.calls.length,0,'write-ahead persistence failure cannot submit');assert.equal(f.store.outbox_by_session[f.id][0],f.a);assert.equal(f.a.deliveryId,'delivery-A');assert.equal(f.a.draft,'A');
    assert.ok(f.a.sendError||f.a.deliveryUnknown,'a failed durable write must visibly pause the intent');await f.send();assert.equal(f.calls.length,0);
    f.store.persistOutbox=()=>true;assert.equal(await f.send(true),true);assert.equal(f.calls[0][2],'delivery-A');assert.equal(f.store.outbox_by_session[f.id][0],f.b);
    const throwing=queueFixture();throwing.mode('ok');throwing.store.persistOutbox=()=>{throw Object.assign(new Error('QuotaExceeded'),{name:'QuotaExceededError'});};assert.equal(await throwing.send(),false);assert.equal(throwing.calls.length,0);assert.equal(throwing.store.outbox_by_session[throwing.id][0],throwing.a);
    const acknowledged=queueFixture();acknowledged.mode('ok');let writes=0;acknowledged.store.persistOutbox=()=>++writes===1;
    assert.equal(await acknowledged.send(),true,'a confirmed ACK cannot become queued after a failed local persistence');assert.equal(acknowledged.calls.length,1);assert.equal(acknowledged.a.deliveryAccepted,true);assert.equal(acknowledged.a.deliveryUnknown,false);assert.ok(acknowledged.a.storageError);
    await acknowledged.send();await acknowledged.send(true);assert.equal(acknowledged.calls.length,1,'an accepted in-memory head can only reconcile local storage');
    acknowledged.store.persistOutbox=()=>true;acknowledged.store.acknowledgeOutboxItem=(id,key,delivery)=>{const head=acknowledged.store.outbox_by_session[id][0];assert.equal(delivery,head.deliveryId);assert.equal(key,head._key);acknowledged.store.removeOutboxItem(id,key);return true;};assert.equal(await acknowledged.send(true),true);assert.equal(acknowledged.store.outbox_by_session[acknowledged.id][0],acknowledged.b);
    await acknowledged.send();assert.deepEqual(acknowledged.calls.map(args=>args[1]),['A','B'],'post-ACK write failure must not resubmit A');assert.equal(acknowledged.store.outbox_by_session[acknowledged.id].length,0);
  });
  await checked('R5 desktop all/selected stop uses authoritative IDs intersected with current client',async()=>{
    const calls=[],confirmations=[];const rows=[{id:'chatgpt-sending',platform:'chatgpt'},{id:'chatgpt-unknown',platform:'chatgpt'},{id:'chatgpt-idle',platform:'chatgpt'},{id:'chatgpt-stopped',platform:'chatgpt'}];
    const store={stoppable_session_ids:['chatgpt-sending','chatgpt-unknown','cursor-busy'],session_runtime_statuses:{},fetchState:async()=>{}};
    const c={_0x520f13:store,lingerClientSessions:{value:rows},lingerSessionIsGrokBot:()=>false,lingerMoreStopPending:{value:false},lingerMoreStopArmed:{value:true},lingerMoreStopTimer:null,lingerBusyCount:{value:2},lingerResetMoreStop(){},_0x485798:{value:true},lingerBatchStopPending:{value:false},_0x5eac9a:{value:new Set(['chatgpt-unknown','chatgpt-idle','cursor-busy'])},_0x2d81b3(){},_0x4ba30c:(a,b,cb)=>confirmations.push(cb),lingerStopSessions:async ids=>{calls.push(Array.from(ids));return {stopped:ids};},setTimeout:()=>0};
    vm.runInNewContext(range(shell,'function lingerSessionStoppable(store, session) {','\n/** Collect authoritative')+range(shell,'  let lingerBusyIdsForClient = ','  let _0x4cf9c4 = ')+'\nthis.all=lingerOnMoreStopAll;this.selected=lingerOnBatchStopSelected;',c);
    await c.all();c.selected();await confirmations[0]();assert.deepEqual(calls,[['chatgpt-sending','chatgpt-unknown'],['chatgpt-unknown']]);
  });
}
const project='C:/reviewed-fixture';
const settings=fs.readFileSync(path.join(__dirname,'settings-smoke.cjs'),'utf8');
const base=new Function(settings.slice(settings.indexOf('const settingsJson ='),settings.indexOf('const stubJs ='))+'\nreturn responses;')();
base.get_state.sessions=[{id:'chatgpt-review',platform:'chatgpt',workspace:project,title:'Review',messages:[]}];base.get_state.activeSessionId='chatgpt-review';base.get_state.bridgeCwd=project;
base.get_state.waitSnapshot={queueLength:0,pendingWaits:[],sessionQueueCounts:{'chatgpt-review':1},sessionFronts:{'chatgpt-review':{parked:false}},sessionRuntimeStatuses:{}};
const catalog={ok:true,models:[{id:'fixture-model',label:'Fixture',efforts:[],params:[]}],model:'fixture-model',effort:''};
const stub=`localStorage.clear();localStorage.setItem('linger:client-engine','chatgpt');window.__calls=[];window.__events=[];window.__mode='busy';window.__responses=${JSON.stringify(base)};
if(location.search.includes('queue'))localStorage.setItem('linger.desktopOutbox.v1',JSON.stringify({'chatgpt-review':[{_key:'A',type:'text',draft:'A',deliveryId:'delivery-A'},{_key:'B',type:'text',draft:'B',deliveryId:'delivery-B'}]}));
const listeners=new Map();let n=1;window.__emit=()=>{for(const [id,r]of listeners)if(r.event==='linger:state')window['_cb'+r.handler]({event:r.event,id,payload:structuredClone(__responses.get_state)});};
window.__TAURI_INTERNALS__={invoke:async(cmd,args={})=>{__calls.push([cmd,structuredClone(args)]);if(cmd==='plugin:event|listen'){const id=n++;listeners.set(id,args);return id;}if(cmd==='plugin:event|unlisten'){listeners.delete(args.eventId);return null;}
if(cmd==='set_active_session'){__responses.get_state.activeSessionId=args.id;__emit();return null;}
if(cmd==='get_recent_workspaces')return [${JSON.stringify(project)}];if(cmd.includes('models')||cmd==='linger_get_session_model')return ${JSON.stringify(catalog)};
if(cmd==='linger_workspace_branches')return {};if(cmd==='linger_create_chatgpt_desktop_session')return new Promise(resolve=>window.__resolveCreate=resolve);
if(cmd==='quick_commands_state')return window.__fixtureQuickCommands||null;
if(cmd==='submit_reply'||cmd==='submit_reply_payload'){if(__mode==='busy')return false;if(__mode==='unknown')throw Object.assign(new Error('delivery_unknown'),{deliveryUnknown:true});if(__mode==='offline')throw new Error('fixture offline');return true;}
return structuredClone(__responses[cmd]??null);},transformCallback:cb=>{const id=n++;window['_cb'+id]=cb;return id;},metadata:{currentWindow:{label:'linger-authorized-main'},currentWebview:{label:'linger-authorized-main'}},plugins:{path:{sep:'\\\\',delimiter:';'}}};`;
const sessions=['sending','unknown','idle','stopped'].map((name,i)=>({id:'chatgpt-'+name,platform:'chatgpt',chatgptTransport:'silent',workspace:project,title:name,messages:[],messageCount:0,lastTs:100-i}));sessions.push({id:'cursor-busy',platform:'cursor',title:'other-client',messages:[]});
const requests=[],streams=new Map();let revision=0,outbox=[{id:'ui-A',deliveryId:'delivery-A',requestId:'delivery-A',status:'unknown',deliveryUnknown:true,editable:false,text:'A',imageCount:1},{id:'ui-B',deliveryId:'delivery-B',requestId:'delivery-B',status:'queued',deliveryUnknown:false,editable:true,text:'B',imageCount:0}];
const frame=view=>({sessions,viewSessionId:view,activeSession:sessions.find(s=>s.id===view)||null,bridgeConnected:true,chatgptPortUp:false,stoppableSessionIds:['chatgpt-sending','chatgpt-unknown','cursor-busy'],composerLive:{'chatgpt-sending':{generating:true},'chatgpt-unknown':{generating:false}},waitSnapshot:{queueLength:0,pendingWaits:[],sessionQueueCounts:{},sessionFronts:{},sessionRuntimeStatuses:{}},busyAuto:{sessions:{},sent:{},pending:[],draftSessionIds:[]},outbox:view==='chatgpt-unknown'?outbox:[],outboxCounts:{'chatgpt-unknown':outbox.length},ts:++revision});
function sendFile(res,file,inject){if(!fs.existsSync(file)||!fs.statSync(file).isFile()){res.writeHead(404);return res.end();}res.setHeader('content-type',file.endsWith('.js')?'text/javascript; charset=utf-8':file.endsWith('.css')?'text/css':file.endsWith('.html')?'text/html; charset=utf-8':'application/octet-stream');let body=fs.readFileSync(file);if(inject)body=body.toString().replace('<head>','<head><script>'+inject+'</script>');res.end(body);}
const server=http.createServer(async(req,res)=>{const u=new URL(req.url,'http://fixture'),route=u.pathname;
  if(route==='/desktop')return sendFile(res,path.join(source,'frontend/index.html'),stub);
  if(route==='/compose'){res.setHeader('content-type','text/html; charset=utf-8');return res.end('<html><head><link rel="stylesheet" href="/assets/linger-compose.css"><script>'+stub+'</script></head><body><script src="/assets/linger-compose.js"></script></body></html>');}
  if(route==='/history'){res.setHeader('content-type','text/html; charset=utf-8');return res.end('<html><body><script src="/assets/linger-mirror-history.js"></script></body></html>');}
  if(route.startsWith('/api/')){let raw='';for await(const chunk of req)raw+=chunk;const body=raw?JSON.parse(raw):{};requests.push({route,method:req.method,body,query:Object.fromEntries(u.searchParams)});const json=v=>{res.setHeader('content-type','application/json');res.end(JSON.stringify(v));};
    if(route==='/api/events'){res.writeHead(200,{'content-type':'text/event-stream'});const entry={res,view:null},key=u.searchParams.get('client');streams.set(key,entry);res.on('close',()=>streams.delete(key));return res.write('event: state\ndata: '+JSON.stringify(frame(null))+'\n\n');}
    if(route==='/api/connection')return json({ok:true,protocolVersion:1,workspaceId:'reviewed-fixture',userId:null,generation:1,capabilities:['account-switch-v1','workspace-guard-v1']});
    if(route==='/api/state')return json(frame(u.searchParams.get('view')));if(route==='/api/view'){const e=streams.get(u.searchParams.get('client'));if(e)e.view=body.sessionId;return json({ok:true,frame:frame(body.sessionId)});}
    if(route==='/api/stop')return json({ok:true,stopped:body.sessionIds||[],failed:[]});
    if(route==='/api/reply-status'){assert.equal(u.searchParams.get('requestId'),'delivery-A');outbox=outbox.filter(v=>v.id!=='ui-A');return json({ok:true,accepted:true,requestId:'delivery-A'});}
    if(route==='/api/mirror/get'||route==='/api/mirror/subscribe')return json({composerId:body.composerId,steps:[],order:[],totalSteps:0});
    return json({ok:true,models:[],clients:[],commands:[]});
  }
  if(route.startsWith('/phone/'))return sendFile(res,path.join(source,'src-tauri/src/mobile/web',route==='/phone/'?'index.html':route.slice(7)),route==='/phone/'?"localStorage.setItem('linger.mobile.clientEngine.v1','chatgpt');":null);
  if(route.startsWith('/assets/'))return sendFile(res,path.join(source,'frontend',route.slice(1)));
  if(['/mirror-history.js','/artifacts.js','/artifacts.css','/workflows.js','/workflows.css','/dev-teams.js','/dev-teams.css'].includes(route))return sendFile(res,path.join(source,'frontend/assets','linger-'+route.slice(1)));
  if(route.startsWith('/format-assets/'))return sendFile(res,path.join(source,'frontend/assets',path.basename(route)));
  return sendFile(res,path.join(source,'src-tauri/src/mobile/web',route.slice(1)));
});
async function browserChecks(){
  const puppeteer=require(path.join(process.env.TEMP,'linger-mobile-probe/node_modules/puppeteer-core'));
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));const origin='http://127.0.0.1:'+server.address().port;
  const browser=await puppeteer.launch({executablePath:'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',headless:true,args:['--no-first-run','--disable-gpu']});
  const page=await browser.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',e=>errors.push(e.message));
  const tap=selector=>page.$eval(selector,n=>n.click());
  try{
    await checked('New conversation quick commands use the desktop drawer library and fill the first message', async () => {
      await page.goto(origin + '/desktop', { waitUntil: 'networkidle2' });
      await tap('.linger-ui-sidebar__new-session');
      const newConversation = '#linger-desktop-create-menu [data-create-mode="conversation"]';
      await page.waitForSelector(newConversation, { visible: true });
      await tap(newConversation);
      const trigger = '[aria-controls="linger-compose-commands"]';
      const list = '#linger-compose-commands';
      const input = '.linger-compose textarea';
      const texts = () => page.$$eval(list + ' button', buttons => buttons.map(button => button.textContent));
      await page.waitForSelector(trigger, { visible: true });
      await page.click(trigger);
      assert.equal((await texts()).length, 5, 'The built-in commands are available when local storage is empty');
      await page.keyboard.press('Escape');
      assert.ok(await page.$eval(trigger, button => document.activeElement === button));
      await page.evaluate(() => localStorage.setItem('linger_custom_commands_v1', JSON.stringify([{ id: 'local', text: 'Local command' }])));
      await page.click(trigger);
      assert.deepEqual(await texts(), ['Local command']);
      await page.keyboard.press('Escape');

      const command = 'Review the changes\nReport the affected tests';
      await page.evaluate(text => {
        window.__fixtureQuickCommands = { loggedIn: true, commands: [{ id: 'account', text }] };
      }, command);
      await page.waitForFunction(() => window.lingerQuickCommands.current()?.[0]?.id === 'account');
      await page.type(input, 'Draft first line');
      await page.click(trigger);
      assert.deepEqual(await texts(), [command]);
      await page.screenshot({ path: path.join(out, 'compose-commands.png') });
      await page.keyboard.press('Enter');
      assert.deepEqual(await page.$eval(input, field => [field.value, document.activeElement === field]),
        ['Draft first line\n' + command, true]);
      assert.equal(await page.evaluate(() => __calls.filter(([name]) => name.startsWith('linger_create_')).length), 0);
      await page.waitForFunction(() => !document.querySelector('.linger-compose .linger-btn-pri').disabled);
      await page.click('.linger-compose .linger-btn-pri');
      await page.waitForFunction(() => !!window.__resolveCreate);
      assert.equal(await page.$eval(trigger, button => button.disabled), true);
      await page.evaluate(() => {
        __mode = 'ok';
        __resolveCreate({ ok: true, sessionId: 'chatgpt-quick-command-fixture', transport: 'desktop' });
      });
      await page.waitForFunction(() => __calls.some(([name]) => name === 'submit_reply' || name === 'submit_reply_payload'));
      assert.equal(await page.evaluate(() => __calls.find(([name]) => name === 'submit_reply' || name === 'submit_reply_payload')[1].text),
        'Draft first line\n' + command);
    });
    await checked('R4 full desktop mounts both consumers without rotating/bypassing an unknown head',async()=>{
      await page.goto(origin+'/desktop?queue',{waitUntil:'networkidle2'});await page.waitForFunction(()=>__calls.some(([c])=>c==='submit_reply'));
      await page.evaluate(()=>{for(let i=0;i<5;i++)__emit();});
      let calls=await page.evaluate(()=>__calls.filter(([c])=>c==='submit_reply'||c==='submit_reply_payload'));assert.equal(calls.length,1);assert.equal(calls[0][1].text,'A');
      const store=await page.evaluate(async()=>{const m=await import('/assets/sessionStore-CmvC1bsE.js');window.__store=m.t();return {keys:Object.keys(__store),queue:JSON.parse(JSON.stringify(__store.outbox_by_session))};});
      assert.deepEqual(store.queue['chatgpt-review'].map(i=>[i._key,i.deliveryId,i.draft]),[['A','delivery-A','A'],['B','delivery-B','B']]);
      await page.evaluate(()=>{__mode='unknown';__store.outbox_by_session['chatgpt-review'][0]._lingerRetryAt=0;__emit();});
      await page.waitForFunction(()=>__calls.filter(([c])=>c==='submit_reply').length===2);
      await page.evaluate(()=>{for(let i=0;i<8;i++)__emit();});
      assert.equal(await page.evaluate(()=>__calls.filter(([c])=>c==='submit_reply').length),2);assert.equal(await page.evaluate(()=>__store.outbox_by_session['chatgpt-review'][0].deliveryUnknown),true);
    });
    await checked('R4 storage quota failure in actual Store and first-message caller preserves exact text/images without claiming a queue',async()=>{
      await page.goto(origin+'/desktop',{waitUntil:'networkidle2'});await page.waitForFunction(()=>!!window.lingerOpenChatgptCompose);
      const queueSource=range(shell,'function lingerQueueComposerSend(store, sessionId, text, images, deliveryId, deliveryUnknown) {','\nvar lingerBotOutboxBusy');
      const keepSource=range(shell,'  function lingerKeepComposePending(res) {','  function lingerOpenDirectCompose(');
      const loaderSource=range(storeSource,'function lingerStoreDeliveryId() {','\nfunction lingerSaveDesktopOutbox(map) {');
      const result=await page.evaluate(async({queueSource,keepSource,loaderSource})=>{
        const m=await import('/assets/sessionStore-CmvC1bsE.js');const store=m.t();const id='chatgpt-review-created';
        __responses.get_state.sessions.push({id,platform:'chatgpt',workspace:'C:/reviewed-fixture',title:'Newly created fixture',messages:[]});__emit();
        const images=[{name:'exact.png',mimeType:'image/png',data:'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII='}];const pending={text:'storage original image question',images,queued:true,deliveryId:'storage-original'};
        const queue=new Function('lingerNewDeliveryId',queueSource+';return lingerQueueComposerSend;')(()=>{throw Error('an existing delivery ID must be preserved');});
        const keep=new Function('_0x520f13','lingerQueueComposerSend',keepSource+';return lingerKeepComposePending;')(store,queue);
        const original=Storage.prototype.setItem;Storage.prototype.setItem=function(key,value){if(key==='linger.desktopOutbox.v1')throw new DOMException('Fixture storage full','QuotaExceededError');return original.call(this,key,value);};
        let checked,unsentQueue,unsentDraft,unknownQueue,error,unsentResult,unknownResult,staleBeforeLoad,staleLoaded,staleChecked;
        try{checked=store.enqueueActionChecked(id,{_key:'quota-probe',type:'text',draft:pending.text,images,deliveryId:'quota-probe'});unsentResult={sessionId:id,asked:true,pending};keep(unsentResult);unsentQueue=JSON.parse(JSON.stringify(store.outbox_by_session[id]||[]));unsentDraft=JSON.parse(JSON.stringify(store.session_drafts[id]));unknownResult={sessionId:id,asked:true,pending:{...pending,queued:false,deliveryUnknown:true,deliveryId:'unknown-original'}};keep(unknownResult);unknownQueue=JSON.parse(JSON.stringify(store.outbox_by_session[id]||[]));error=store.outbox_enqueue_error;
          original.call(localStorage,'linger.desktopOutbox.v1',JSON.stringify({[id]:[{_key:'withdrawn-A',type:'text',draft:'WITHDRAWN_A_MUST_NOT_RETURN',deliveryId:'withdrawn-A'}]}));original.call(localStorage,'linger.desktopOutbox.v1.stale','1');
          staleChecked=store.enqueueActionChecked(id,{_key:'new-B',type:'text',draft:'NEW_B_UNSAVED',deliveryId:'new-B'});staleBeforeLoad=localStorage.getItem('linger.desktopOutbox.v1.stale');
          const loader=new Function(loaderSource+';return lingerLoadDesktopOutbox;')();staleLoaded=loader();
        }
        finally{Storage.prototype.setItem=original;}
        return {checked,queue:unsentQueue,draft:unsentDraft,unknownQueue,error,unsentResult,unknownResult,staleChecked,staleBeforeLoad,staleLoaded,imageUrl:'data:image/png;base64,'+images[0].data,calls:__calls.filter(([c])=>c==='submit_reply'||c==='submit_reply_payload')};
      },{queueSource,keepSource,loaderSource});
      fs.writeFileSync(path.join(out,'storage-result.json'),JSON.stringify(result,null,2));
      assert.equal(result.checked,false);assert.deepEqual(result.queue,[]);assert.equal(result.calls.length,0);assert.equal(result.draft.draft,'storage original image question');assert.equal(result.draft.images.length,1);assert.equal(result.draft.images[0].data_url,result.imageUrl);
      assert.equal(result.unknownQueue.length,1);assert.equal(result.unknownQueue[0].deliveryId,'unknown-original');assert.equal(result.unknownQueue[0].deliveryUnknown,true);assert.ok(result.unknownQueue[0].storageError);assert.equal(result.unknownQueue[0].images[0].data,result.imageUrl.split(',')[1]);assert.ok(result.error);
      assert.equal(result.unsentResult.asked,false);assert.equal(result.unknownResult.asked,false);assert.ok(result.unsentResult.pending.storageError);assert.ok(result.unknownResult.pending.storageError);
      assert.equal(result.staleChecked,false);assert.equal(result.staleBeforeLoad,'1','a rejected write cannot clear the old withdrawn-queue tombstone');assert.deepEqual(result.staleLoaded,{},'the real loader must not resurrect withdrawn A after quota rejection of B');
      // Exercise the complete real onCreated callback: KeepPending precedes
      // OpenCreated/Activate (which also owns the optimistic frame guard).
      for(const earlyActive of (earlyActiveOnly?[true]:[false,true])){
      if(earlyActive)await page.goto(origin+'/desktop',{waitUntil:'networkidle2'});
      await tap('.linger-ui-sidebar__new-session');await page.waitForSelector('#linger-desktop-create-menu [data-create-mode="conversation"]',{visible:true});await tap('#linger-desktop-create-menu [data-create-mode="conversation"]');await page.waitForSelector('.linger-compose textarea',{visible:true});
      await page.type('.linger-compose textarea','storage original image question');const image=path.join(out,'quota-visible.png');fs.writeFileSync(image,Buffer.from(result.imageUrl.split(',')[1],'base64'));await(await page.$('.linger-compose input[type=file]')).uploadFile(image);await page.waitForSelector('.linger-compose__shots img');
      await page.evaluate(()=>{__mode='busy';window.__storageOriginal=Storage.prototype.setItem;Storage.prototype.setItem=function(key,value){if(key==='linger.desktopOutbox.v1')throw new DOMException('Fixture storage full','QuotaExceededError');return __storageOriginal.call(this,key,value);};});
      try{
        await tap('.linger-compose .linger-btn-pri');await page.waitForFunction(()=>!!__resolveCreate);
        await page.evaluate(async earlyActive=>{const id=earlyActive?'chatgpt-early-active':'chatgpt-visible-created';window.__fixtureStore=(await import('/assets/sessionStore-CmvC1bsE.js')).t();__responses.get_state.sessions.push({id,platform:'chatgpt',workspace:'C:/reviewed-fixture',title:'Visible new fixture',messages:[]});if(earlyActive){__responses.get_state.activeRevision=1001;__responses.get_state.activeSessionId=id;}__emit();},earlyActive);
        if(earlyActive){await page.waitForFunction(()=>__fixtureStore.active_session_id==='chatgpt-early-active');await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));assert.equal(await page.$eval('.linger-ui-composer__editable',n=>n.textContent.includes('storage original image question')),false,'early active frame must paint the empty newly created composer before the delayed create ACK');}
        await page.evaluate(earlyActive=>__resolveCreate({ok:true,sessionId:earlyActive?'chatgpt-early-active':'chatgpt-visible-created',transport:'desktop',draft:true}),earlyActive);
        try{await page.waitForFunction(()=>document.querySelector('.linger-ui-composer__editable')?.textContent.includes('storage original image question'));}
        catch(error){const state=await page.evaluate(()=>({active:__fixtureStore.active_session_id,drafts:JSON.parse(JSON.stringify(__fixtureStore.session_drafts)),calls:__calls,composer:document.querySelector('.linger-ui-composer')?.innerText}));fs.writeFileSync(path.join(out,'early-active-state.json'),JSON.stringify(state,null,2));await page.screenshot({path:path.join(out,'early-active.png')});throw error;}
        assert.equal(await page.evaluate(()=>__responses.get_state.activeSessionId),earlyActive?'chatgpt-early-active':'chatgpt-visible-created');
        const delivered=await page.evaluate(earlyActive=>__calls.filter(([c,args])=>c==='submit_reply_payload'&&args.sessionId===(earlyActive?'chatgpt-early-active':'chatgpt-visible-created')),earlyActive);assert.equal(delivered.length,1);assert.equal(delivered[0][1].images.length,1);
      }finally{await page.evaluate(()=>{Storage.prototype.setItem=__storageOriginal;});}
      }
    });
    await checked('R7 retained first-message images cannot be removed or changed before same-ID retry after reopen',async()=>{
      for(const mode of ['busy','unknown','offline']){
        await page.goto(origin+'/compose',{waitUntil:'networkidle2'});const image=path.join(out,'retained.png');fs.writeFileSync(image,Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII=','base64'));
        const open=()=>page.evaluate(project=>lingerOpenChatgptCompose({paths:[project],preferred:project,current:project}),project);
        await open();await page.waitForSelector('.linger-compose textarea',{visible:true});await page.type('.linger-compose textarea','retained exact question');await(await page.$('.linger-compose input[type=file]')).uploadFile(image);await page.waitForSelector('.linger-compose__shots img');
        assert.equal(await page.$eval('.linger-compose__shot-x',n=>n.disabled),false,'ordinary unsent images remain removable');await tap('.linger-compose__shot-x');assert.equal((await page.$$('.linger-compose__shots img')).length,0);
        await(await page.$('.linger-compose input[type=file]')).uploadFile(image);await page.waitForSelector('.linger-compose__shots img');await tap('.linger-compose .linger-btn-pri');await page.waitForFunction(()=>!!__resolveCreate);
        await page.evaluate(mode=>{__mode=mode;__resolveCreate({ok:true,sessionId:'chatgpt-retained',transport:'desktop'});},mode);await page.waitForFunction(()=>document.querySelector('.linger-compose .linger-btn-pri').textContent.includes('首句')||document.querySelector('.linger-compose .linger-btn-pri').textContent.includes('核对发送'));
        const first=await page.evaluate(()=>__calls.find(([c])=>c==='submit_reply_payload')[1]);await page.keyboard.press('Escape');await open();await page.waitForSelector('.linger-compose__shots img');
        assert.equal(await page.$eval('.linger-compose__shot-x',n=>n.disabled),true,'retained payload must be immutable while its original receipt is pending');
        await page.$eval('.linger-compose__shot-x',n=>{n.click();n.dispatchEvent(new MouseEvent('click',{bubbles:true}));});assert.equal((await page.$$('.linger-compose__shots img')).length,1);
        await page.evaluate(()=>__mode='ok');await tap('.linger-compose .linger-btn-pri');await page.waitForFunction(()=>__calls.filter(([c])=>c==='submit_reply_payload').length===2);
        const calls=await page.evaluate(()=>__calls.filter(([c])=>c==='submit_reply_payload').map(([,args])=>args));assert.deepEqual(calls[1],first);assert.equal(await page.evaluate(()=>__calls.filter(([c])=>c==='linger_create_chatgpt_desktop_session').length),1);
      }
    });
    await checked('R7 delayed ChatGPT create sends old image/text once with old callback after opening Cursor',async()=>{
      for(const mode of ['ok','busy','unknown']){
      await page.goto(origin+'/compose',{waitUntil:'networkidle2'});const image=path.join(out,'image.png');fs.writeFileSync(image,Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j15kAAAAASUVORK5CYII=','base64'));
      await page.evaluate(project=>lingerOpenChatgptCompose({paths:[project],preferred:project,current:project,onCreated:v=>__events.push(['old',v]),onToast:(...v)=>__events.push(['oldtoast',v])}),project);
      await page.waitForSelector('.linger-compose textarea',{visible:true});await page.type('.linger-compose textarea','OLD exact image question');await (await page.$('.linger-compose input[type=file]')).uploadFile(image);await page.waitForSelector('.linger-compose__shots img');await tap('.linger-compose .linger-btn-pri');await page.waitForFunction(()=>!!__resolveCreate);
      await page.keyboard.press('Escape');await page.evaluate(project=>lingerOpenCursorCompose({paths:[project],preferred:project,current:project,onCreated:v=>__events.push(['new',v])}),project);await page.waitForSelector('.linger-compose textarea',{visible:true});await page.type('.linger-compose textarea','NEW CURSOR draft');
      const before=await page.$eval('.linger-compose',n=>({text:n.querySelector('textarea').value,title:n.querySelector('.linger-compose__title')?.textContent,disabled:n.querySelector('.linger-btn-pri').disabled}));
      await page.evaluate(mode=>{__mode=mode;__resolveCreate({ok:true,sessionId:'chatgpt-old-created',transport:'desktop'});},mode);await page.waitForFunction(()=>__events.some(e=>e[0]==='old'));
      const sent=await page.evaluate(()=>__calls.filter(([c])=>c==='submit_reply'||c==='submit_reply_payload'));assert.equal(sent.length,1);assert.equal(sent[0][1].sessionId,'chatgpt-old-created');assert.equal(sent[0][1].text,'OLD exact image question');assert.equal(sent[0][1].images.length,1);
      assert.equal(await page.evaluate(()=>__events.filter(e=>e[0]==='old').length),1);assert.equal(await page.evaluate(()=>__events.filter(e=>e[0]==='new').length),0);
      const created=await page.evaluate(()=>__events.find(e=>e[0]==='old')[1]);assert.equal(created.sessionId,'chatgpt-old-created');assert.equal(created.asked,mode!=='unknown');
      if(mode==='ok')assert.equal(created.pending,null);else{assert.equal(created.pending.text,'OLD exact image question');assert.equal(created.pending.images.length,1);assert.equal(created.pending.deliveryId,sent[0][1].deliveryId);assert.equal(created.pending.deliveryUnknown,mode==='unknown');}
      const after=await page.$eval('.linger-compose',n=>({text:n.querySelector('textarea').value,title:n.querySelector('.linger-compose__title')?.textContent,disabled:n.querySelector('.linger-btn-pri').disabled}));assert.deepEqual(after,before);assert.equal(await page.$eval('.linger-compose',n=>n.hidden),false);
      }
    });
    await checked('R2 shared PC/phone history rejects nonprogress/overcount without immediate polling loop',async()=>{
      await page.goto(origin+'/history',{waitUntil:'networkidle2'});await page.evaluate(()=>{__calls=[];const step=(id,sequence)=>({bubbleId:id,sequence,label:id,revision:'r1',createdAt:'2026-10-27T00:00:00Z'});window.__stage=0;lingerMirrorArchive.open('owned',async request=>{__calls.push(request);if(__calls.length>8)throw Error('fixture guard: runaway pagination');if(__stage===0)return {steps:[step('one',1)],totalSteps:1,hasMore:true,before:'same',sourceGeneration:'g1'};if(__stage===1)return {steps:[step('one',1)],totalSteps:1,hasMore:true,before:request.before||'same',sourceGeneration:'g1'};return {steps:[step('two',2),step('three',3)],totalSteps:1,hasMore:true,before:'same',sourceGeneration:'g1'};},{live:false});});
      await page.waitForFunction(()=>document.querySelector('.archive-note')?.textContent.includes('已加载 1'));
      await page.evaluate(()=>__stage=1);await tap('.archive-older');await page.waitForFunction(()=>document.querySelector('.archive-note').textContent.includes('没有前进'));
      assert.equal(await page.evaluate(()=>__calls.length),2);await page.evaluate(()=>__stage=2);await page.$$eval('.linger-archive header button',nodes=>nodes.find(n=>n.textContent==='刷新最新').click());await page.waitForFunction(()=>document.querySelector('.archive-note').textContent.includes('条数不一致'));assert.equal(await page.evaluate(()=>__calls.length),3);
      await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));assert.equal(await page.evaluate(()=>__calls.length),3);assert.equal(await page.evaluate(()=>__calls[1].sourceGeneration),'g1');
    });
    await checked('R5 phone all/selected submits silent unknown/sending with empty WaitState and excludes other client',async()=>{
      await page.goto(origin+'/phone/?k=fixture',{waitUntil:'networkidle2'});
      await page.waitForSelector('#session-list .session-item');await tap('#engine-more');await tap('#engine-more-menu [data-engine="chatgpt"]');
      if(await page.$eval('#chat-screen',n=>!n.hidden))await tap('#back-btn');
      await page.waitForFunction(()=>document.querySelector('#list-stop-all').dataset.engine==='chatgpt');
      await tap('#list-tools-trigger');await page.waitForSelector('#stop-all-btn',{visible:true});await tap('#stop-all-btn');await tap('#stop-all-btn');await page.waitForFunction(()=>!document.querySelector('#stop-all-btn').disabled&&document.querySelector('#stop-all-label').textContent==='停止全部');
      assert.deepEqual(requests.filter(r=>r.route==='/api/stop').at(-1).body.sessionIds,['chatgpt-sending','chatgpt-unknown']);
      if(!(await page.$eval('#list-tools',n=>n.open)))await tap('#list-tools-trigger');await tap('#select-btn');await tap('#select-all');await tap('#select-stop');await tap('#select-stop');
      await page.waitForFunction(()=>!document.querySelector('#select-stop').disabled&&!document.querySelector('#select-stop').classList.contains('confirm'));assert.deepEqual(requests.filter(r=>r.route==='/api/stop').at(-1).body.sessionIds,['chatgpt-sending','chatgpt-unknown']);
    });
    await checked('R6 phone unknown exposes GET original delivery only and accepted removes A while B remains',async()=>{
      await tap('#select-cancel');await page.$eval('.session-item[data-session-id="chatgpt-unknown"]',n=>n.click());await page.waitForSelector('[data-outbox-id="ui-A"]');
      const text=await page.$eval('[data-outbox-id="ui-A"]',n=>n.textContent);assert.match(text,/核对状态/);assert.doesNotMatch(text,/修改|对接/);
      await page.$eval('[data-outbox-id="ui-A"] button',n=>n.click());await page.waitForFunction(()=>!document.querySelector('[data-outbox-id="ui-A"]'));
      assert.equal(await page.$('[data-outbox-id="ui-B"]')!==null,true);const req=requests.filter(r=>r.route==='/api/reply-status').at(-1);assert.equal(req.method,'GET');assert.equal(req.query.requestId,'delivery-A');
      assert.equal(requests.filter(r=>['/api/reply','/api/outbox/hold','/api/outbox/update','/api/outbox/flush'].includes(r.route)).length,0);
    });
    assert.deepEqual(errors,[]);await page.screenshot({path:path.join(out,'final.png')});
  }finally{await browser.close();for(const e of streams.values())e.res.end();await new Promise(resolve=>server.close(resolve));report.ownedBrowserExited=true;}
}
(async()=>{try{await vmChecks();if(!vmOnly)await browserChecks();report.passed=!!report.checks.length&&report.checks.every(v=>v.passed);}catch(e){report.error=String(e.stack||e);}finally{fs.writeFileSync(path.join(out,'result.json'),JSON.stringify(report,null,2));console.log('RESULT '+path.join(out,'result.json'));if(!report.passed)process.exitCode=1;}})();
